//! Where the user's files live.
//!
//! Resolution order for each value: environment variable, then the config
//! file (`VICTORY_CONFIG`, else `./victory.toml`), then the default.
//! See `victory.example.toml` at the repository root.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::policy::ensure_outside_repo;

#[derive(Debug, Default, Clone)]
pub struct Config {
    /// The user's dump of the title.
    pub game_dir: Option<PathBuf>,
    /// Folder containing the PC FidelityFX upscaler for the optional FSR profile.
    pub fidelityfx_dir: Option<PathBuf>,
    /// Root for all derived data. Always outside the repository.
    pub cache_dir: PathBuf,
    /// What titles write and must keep (persistent local storage). Never
    /// inside the cache, which may be deleted at any time.
    pub data_dir: PathBuf,
    /// Other titles used to exercise platform-level code.
    pub test_titles: Vec<PathBuf>,
    /// The config file that was read, if any.
    pub source: Option<PathBuf>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    #[serde(default)]
    paths: FilePaths,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FilePaths {
    game_dir: Option<PathBuf>,
    fidelityfx_dir: Option<PathBuf>,
    cache_dir: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    #[serde(default)]
    test_titles: Vec<PathBuf>,
}

impl Config {
    /// Loads configuration from the environment and the config file.
    pub fn load() -> Result<Self> {
        let explicit = explicit_config_path(|k| std::env::var_os(k));
        let path = explicit
            .clone()
            .unwrap_or_else(|| PathBuf::from("victory.toml"));
        let file = if path.is_file() {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            Some((path, text))
        } else if let Some(p) = explicit {
            anyhow::bail!(
                "VICTORY_CONFIG points at {}, which does not exist",
                p.display()
            );
        } else {
            None
        };
        let (source, parsed) = match file {
            Some((path, text)) => {
                let parsed: FileConfig =
                    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
                (Some(path), parsed)
            }
            None => (None, FileConfig::default()),
        };
        Self::resolve(parsed.paths, source, |k| std::env::var_os(k))
    }

    fn resolve(
        file: FilePaths,
        source: Option<PathBuf>,
        env: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Self> {
        let env_path = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let test_titles = match env("VICTORY_TEST_TITLES") {
            Some(v) if !v.is_empty() => std::env::split_paths(&v)
                .filter(|p| !p.as_os_str().is_empty())
                .collect(),
            _ => file.test_titles,
        };
        let cache_dir = env_path("VICTORY_CACHE_DIR")
            .or(file.cache_dir)
            .map_or_else(|| default_dir("cache"), Ok)?;
        let data_dir = env_path("VICTORY_DATA_DIR")
            .or(file.data_dir)
            .map_or_else(|| default_dir("data"), Ok)?;
        Ok(Config {
            game_dir: env_path("VICTORY_GAME_DIR").or(file.game_dir),
            fidelityfx_dir: env_path("VICTORY_FIDELITYFX_DIR").or(file.fidelityfx_dir),
            cache_dir,
            data_dir,
            test_titles,
            source,
        })
    }

    /// The game directory, or a helpful error if it is not configured.
    pub fn require_game_dir(&self) -> Result<&Path> {
        self.game_dir.as_deref().context(
            "no game directory configured: set VICTORY_GAME_DIR or [paths].game_dir in \
             victory.toml (see victory.example.toml)",
        )
    }

    /// Returns `<cache>/<sub>`, creating it, after checking the asset policy.
    pub fn cache_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.cache_dir, sub)
    }

    /// Returns `<data>/<sub>`, creating it, after checking the asset policy.
    pub fn data_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.data_dir, sub)
    }
}

/// The config file explicitly named by the environment, if any. An empty
/// `VICTORY_CONFIG` means unset, like the other path variables.
fn explicit_config_path(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    env("VICTORY_CONFIG")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn subdir(root: &Path, sub: &str) -> Result<PathBuf> {
    let dir = root.join(sub);
    ensure_outside_repo(&dir)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

fn default_dir(name: &str) -> Result<PathBuf> {
    Ok(user_root()?.join(name))
}

/// Shared parent for settings, title data and derived caches.
pub fn user_root() -> Result<PathBuf> {
    resolve_user_root(std::env::var_os("VICTORY_HOME"), default_user_root)
}

fn resolve_user_root(value: Option<std::ffi::OsString>, default: impl FnOnce() -> Result<PathBuf>) -> Result<PathBuf> {
    match value.filter(|v| !v.is_empty()) {
        Some(root) => {
            let path = PathBuf::from(root);
            ensure_outside_repo(&path)?;
            Ok(path)
        }
        None => default(),
    }
}

fn default_user_root() -> Result<PathBuf> {
    static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    if let Some(root) = ROOT.get() {
        return Ok(root.clone());
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .context("cannot determine a user directory; set VICTORY_CACHE_DIR and VICTORY_DATA_DIR")?;
    let root = root_at(&base)?;
    Ok(ROOT.get_or_init(|| root).clone())
}

const LEGACY: &str = "revictory";

fn root_at(base: &Path) -> Result<PathBuf> {
    ensure_outside_repo(base)?;
    // Already moved (`vicity` a folder, `revictory` the link to it or any
    // other entry that is no real folder): nothing to do, so nothing is
    // touched, not even the lock file. A short helper start (the gate's
    // first start of the exe, `launcher --print`) must never be the one
    // that changes the folders.
    if settled(base) {
        return Ok(base.join("vicity"));
    }
    std::fs::create_dir_all(base)?;
    // The persistent file is only a lock identity. Windows releases the exclusive
    // handle even if the owner crashes halfway through migration.
    #[cfg(windows)]
    let _lock = {
        use std::os::windows::fs::OpenOptionsExt;
        loop {
            match std::fs::OpenOptions::new().create(true).truncate(false).write(true)
                .share_mode(0).open(base.join(".vicity-migration.lock")) {
                Ok(file) => break file,
                Err(e) if e.raw_os_error() == Some(32) =>
                    std::thread::sleep(std::time::Duration::from_millis(20)),
                Err(e) => return Err(e.into()),
            }
        }
    };
    let old = base.join(LEGACY);
    let new = base.join("vicity");
    let metadata = |p: &Path| match std::fs::symlink_metadata(p) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    };
    let legacy = metadata(&old)?;
    let real_dir = |m: &std::fs::Metadata| {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if m.file_attributes() & 0x400 != 0 { return false; }
        }
        m.is_dir()
    };
    let migrated;
    if metadata(&new)?.is_some() {
        migrated = false;
        anyhow::ensure!(new.is_dir(), "{} is not a directory", new.display());
        if legacy.as_ref().is_some_and(real_dir) {
            tracing::warn!("Both data folders exist. Using {} and preserving {}", new.display(), old.display());
        }
    } else if legacy.as_ref().is_some_and(real_dir) {
        if let Err(e) = std::fs::rename(&old, &new) {
            tracing::warn!("Migration failed ({e}). Using {} for this run", old.display());
            return Ok(old);
        }
        migrated = true;
    } else {
        migrated = false;
        std::fs::create_dir(&new)?;
    }
    // Also repair an interrupted rename on the next launch.
    if metadata(&old)?.is_none() {
        #[cfg(windows)]
        let link = std::process::Command::new("cmd.exe").current_dir(base)
            .args(["/d", "/c", "mklink", "/J", LEGACY, "vicity"]).output()
            .and_then(|r| if r.status.success() { Ok(()) } else {
                Err(std::io::Error::other(String::from_utf8_lossy(&r.stderr).into_owned()))
            });
        #[cfg(not(windows))]
        let link = std::os::unix::fs::symlink("vicity", &old);
        if let Err(e) = link {
            if migrated && metadata(&old)?.is_none() {
                if std::fs::rename(&new, &old).is_ok() {
                    tracing::warn!("Could not create compatibility link ({e}). Restored {} for this run", old.display());
                    return Ok(old);
                }
            }
            tracing::warn!("Could not create compatibility link {} ({e}). Will retry next start", old.display());
        }
    }
    Ok(new)
}

/// `vicity` is a folder and `revictory` exists but is no real folder (the
/// junction the move leaves): the state [`root_at`] ends in.
fn settled(base: &Path) -> bool {
    let new_is_dir = std::fs::metadata(base.join("vicity")).is_ok_and(|m| m.is_dir());
    let legacy_real_dir = match std::fs::symlink_metadata(base.join(LEGACY)) {
        Ok(m) => {
            #[cfg(windows)]
            let link = {
                use std::os::windows::fs::MetadataExt;
                m.file_attributes() & 0x400 != 0
            };
            #[cfg(not(windows))]
            let link = m.file_type().is_symlink();
            Some(m.is_dir() && !link)
        }
        Err(_) => None,
    };
    new_is_dir && legacy_real_dir == Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn override_skips_migration() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        std::fs::create_dir(base.join(LEGACY)).unwrap();
        let custom = base.join("custom");
        assert_eq!(resolve_user_root(Some(custom.clone().into()), || root_at(base)).unwrap(), custom);
        assert!(!base.join("vicity").exists());
    }

    #[test]
    fn fresh_root_and_repeat_start() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        assert_eq!(root_at(base).unwrap(), base.join("vicity"));
        std::fs::write(base.join("vicity/settings"), "saved").unwrap();
        assert_eq!(root_at(base).unwrap(), base.join("vicity"));
        assert_eq!(std::fs::read(base.join(LEGACY).join("settings")).unwrap(), b"saved");
    }

    #[test]
    fn unrelated_legacy_file_is_preserved() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        std::fs::write(base.join(LEGACY), "keep").unwrap();
        assert_eq!(root_at(base).unwrap(), base.join("vicity"));
        assert_eq!(std::fs::read(base.join(LEGACY)).unwrap(), b"keep");
    }

    #[test]
    fn existing_new_folder_repairs_missing_link() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        std::fs::create_dir(base.join("vicity")).unwrap();
        std::fs::write(base.join("vicity/save"), "keep").unwrap();
        assert_eq!(root_at(base).unwrap(), base.join("vicity"));
        assert_eq!(std::fs::read(base.join(LEGACY).join("save")).unwrap(), b"keep");
    }

    /// The state on a PC after the move: `vicity` a real folder and
    /// `revictory` the junction to it. Without VICTORY_HOME the root is
    /// `vicity` and nothing in the parent changes (no lock file, the link
    /// and the files kept as they are).
    #[test]
    fn moved_folder_and_link_are_left_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        std::fs::create_dir(base.join("vicity")).unwrap();
        std::fs::write(base.join("vicity/save"), "keep").unwrap();
        #[cfg(windows)]
        {
            let made = std::process::Command::new("cmd.exe").current_dir(base)
                .args(["/d", "/c", "mklink", "/J", LEGACY, "vicity"]).output().unwrap();
            assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        }
        #[cfg(not(windows))]
        std::os::unix::fs::symlink("vicity", base.join(LEGACY)).unwrap();
        let names = |b: &Path| {
            let mut v: Vec<_> = std::fs::read_dir(b).unwrap().map(|e| e.unwrap().file_name()).collect();
            v.sort();
            v
        };
        let before = names(base);
        let modified = std::fs::symlink_metadata(base.join(LEGACY)).unwrap().modified().unwrap();
        assert!(settled(base));
        assert_eq!(resolve_user_root(None, || root_at(base)).unwrap(), base.join("vicity"));
        assert_eq!(names(base), before);
        assert!(!base.join(".vicity-migration.lock").exists());
        let link = std::fs::symlink_metadata(base.join(LEGACY)).unwrap();
        assert_eq!(link.modified().unwrap(), modified);
        assert!(!settled_real_dir(&link));
        assert_eq!(std::fs::read(base.join(LEGACY).join("save")).unwrap(), b"keep");
        assert_eq!(names(&base.join("vicity")), vec![std::ffi::OsString::from("save")]);
    }

    fn settled_real_dir(m: &std::fs::Metadata) -> bool {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if m.file_attributes() & 0x400 != 0 { return false; }
        }
        m.is_dir() && !m.file_type().is_symlink()
    }

    #[test]
    fn two_real_folders_preserve_both() {
        let temp = tempfile::tempdir().unwrap();
        for dir in [LEGACY, "vicity"] {
            let path = temp.path().join(dir);
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("save"), dir).unwrap();
        }
        assert_eq!(root_at(temp.path()).unwrap(), temp.path().join("vicity"));
        for dir in [LEGACY, "vicity"] {
            assert_eq!(std::fs::read_to_string(temp.path().join(dir).join("save")).unwrap(), dir);
        }
    }

    #[cfg(windows)]
    #[test]
    fn concurrent_migration_preserves_cache_and_alias() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let old = base.join(LEGACY);
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("cache"), b"cache").unwrap();
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    start.wait();
                    assert_eq!(root_at(base).unwrap(), base.join("vicity"));
                });
            }
        });
        assert_eq!(std::fs::read(base.join("vicity/cache")).unwrap(), b"cache");
        std::fs::write(old.join("settings"), b"new").unwrap();
        assert_eq!(std::fs::read(base.join("vicity/settings")).unwrap(), b"new");
    }

    #[cfg(windows)]
    #[test]
    fn busy_folder_retries_after_handle_closes() {
        use std::os::windows::fs::OpenOptionsExt;
        let temp = tempfile::tempdir().unwrap();
        let old = temp.path().join(LEGACY);
        std::fs::create_dir(&old).unwrap();
        let handle = std::fs::OpenOptions::new().read(true).share_mode(1)
            .custom_flags(0x02000000).open(&old).unwrap();
        assert_eq!(root_at(temp.path()).unwrap(), old);
        assert!(!temp.path().join("vicity").exists());
        drop(handle);
        assert_eq!(root_at(temp.path()).unwrap(), temp.path().join("vicity"));
    }

    #[test]
    fn environment_overrides_file() {
        let file = FilePaths {
            game_dir: Some("from-file".into()),
            cache_dir: Some("cache-from-file".into()),
            data_dir: Some("data-from-file".into()),
            ..Default::default()
        };
        let env = |k: &str| (k == "VICTORY_GAME_DIR").then(|| OsString::from("from-env"));
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(cfg.game_dir.unwrap(), PathBuf::from("from-env"));
        assert_eq!(cfg.cache_dir, PathBuf::from("cache-from-file"));
    }

    #[test]
    fn data_and_cache_overrides_remain_independent() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("title-saves");
        let cache = temp.path().join("pipeline-cache");
        let cfg = Config::resolve(FilePaths::default(), None, |key| match key {
            "VICTORY_DATA_DIR" => Some(data.clone().into()),
            "VICTORY_CACHE_DIR" => Some(cache.clone().into()),
            _ => None,
        }).unwrap();
        assert_eq!(cfg.data_dir, data);
        assert_eq!(cfg.cache_dir, cache);
    }

    #[test]
    fn empty_env_values_are_ignored() {
        let file = FilePaths {
            game_dir: Some("from-file".into()),
            cache_dir: Some("cache-from-file".into()),
            data_dir: Some("data-from-file".into()),
            ..Default::default()
        };
        let env = |k: &str| (k == "VICTORY_GAME_DIR").then(OsString::new);
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(cfg.game_dir.unwrap(), PathBuf::from("from-file"));
    }

    #[test]
    fn empty_test_titles_env_is_ignored() {
        let file = FilePaths {
            test_titles: vec!["from-file".into()],
            cache_dir: Some("cache-from-file".into()),
            data_dir: Some("data-from-file".into()),
            ..Default::default()
        };
        let env = |k: &str| (k == "VICTORY_TEST_TITLES").then(OsString::new);
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(cfg.test_titles, vec![PathBuf::from("from-file")]);
    }

    #[test]
    fn test_titles_env_splits_paths() {
        let value = std::env::join_paths(["first", "second"]).unwrap();
        let file = FilePaths { cache_dir: Some("cache".into()), data_dir: Some("data".into()), ..Default::default() };
        let env = |k: &str| (k == "VICTORY_TEST_TITLES").then(|| value.clone());
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(
            cfg.test_titles,
            vec![PathBuf::from("first"), PathBuf::from("second")]
        );
    }

    #[test]
    fn empty_config_env_is_ignored() {
        let empty = |k: &str| (k == "VICTORY_CONFIG").then(OsString::new);
        assert_eq!(explicit_config_path(empty), None);
        let set = |k: &str| (k == "VICTORY_CONFIG").then(|| OsString::from("custom.toml"));
        assert_eq!(
            explicit_config_path(set),
            Some(PathBuf::from("custom.toml"))
        );
    }

    #[test]
    fn example_config_parses() {
        let text = include_str!("../../../victory.example.toml");
        let parsed: FileConfig = toml::from_str(text).unwrap();
        assert!(parsed.paths.game_dir.is_some());
    }

    #[test]
    fn cache_inside_repo_is_refused() {
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("cache");
        let cfg = Config {
            cache_dir: inside,
            ..Default::default()
        };
        assert!(cfg.cache_subdir("x").is_err());
    }

    #[test]
    fn data_inside_repo_is_refused() {
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        let cfg = Config {
            data_dir: inside,
            ..Default::default()
        };
        assert!(cfg.data_subdir("x").is_err());
    }
}
