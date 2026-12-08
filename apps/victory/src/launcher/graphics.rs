//! Launcher controls backed by title settings or runtime environment switches.

use std::collections::BTreeMap;

use super::choices::{Choices, extra};

pub(super) struct Detail {
    pub label: &'static str,
    pub help: &'static str,
    key: &'static str,
    values: &'static [&'static str],
    labels: &'static [&'static str],
    /// Inherit the measured value until the user supplies an override.
    inherit: bool,
}

// The same four ordinary tiers offered in the in-game quality menu.
const LEVELS: &[&str] = &["0", "1", "2", "3"];
const LEVEL_LABELS: &[&str] = &["Level 0", "Level 1", "Level 2", "Level 3"];

pub(super) const DETAILS: &[Detail] = &[
    Detail {
        label: "Texture detail", key: "textureQuality", inherit: true,
        help: "Higher levels keep finer surface detail and use more graphics memory.",
        values: LEVELS, labels: LEVEL_LABELS,
    },
    Detail {
        label: "Detail distance", key: "lodScale", inherit: true,
        help: "Keep detailed models visible farther away. Longer distances give the processor and graphics card more scene work.",
        values: &["0.5", "0.75", "0.85", "1"], labels: &["50%", "75%", "85%", "100%"],
    },
    Detail {
        label: "Grass distance", key: "grassLod", inherit: true,
        help: "Draw grass farther from the camera. Longer distances increase geometry work on the graphics card.",
        values: &["0.25", "0.5", "1", "1.5"], labels: &["25%", "50%", "100%", "150%"],
    },
    Detail {
        label: "Small-object culling", key: "smallCullThreshold", inherit: true,
        help: "A larger threshold hides small distant objects sooner, reducing draw work for the processor and card.",
        values: &["0", "0.5", "1", "2", "4"], labels: &["0", "0.5", "1", "2", "4"],
    },
    Detail {
        label: "Sun shadow resolution", key: "directionalShadowQuality", inherit: true,
        help: "Larger shadow maps give sunlight sharper edges and use more graphics memory and rendering time.",
        values: &["1", "0", "2", "3"], labels: &["1280 px", "1536 px", "2048 px", "4096 px"],
    },
    Detail {
        label: "Reflections", key: "reflectionQuality", inherit: true,
        help: "Raise the detail of reflected scenery at a cost in graphics time.",
        values: LEVELS, labels: LEVEL_LABELS,
    },
    Detail {
        label: "Indirect lighting", key: "globalIlluminationQuality", inherit: true,
        help: "Raise the quality of bounced light. This costs graphics time in lit scenes.",
        values: LEVELS, labels: LEVEL_LABELS,
    },
    Detail {
        label: "Volumetrics", key: "volumetricsQuality", inherit: true,
        help: "Raise the quality of fog and shafts of light at a cost in graphics time.",
        values: LEVELS, labels: LEVEL_LABELS,
    },
    Detail {
        label: "Particles", key: "particleQuality", inherit: true,
        help: "Raise the quality of effects such as smoke and sparks. Busy effects can take more graphics time.",
        values: LEVELS, labels: LEVEL_LABELS,
    },
    Detail {
        label: "FSR sharpening", key: "VICTORY_FSR_SHARPNESS", inherit: true,
        help: "Increase edge contrast after upscaling. This adjusts the existing graphics pass and has little processor cost.",
        values: &["0", "0.25", "0.5", "0.75", "1"], labels: &["Off", "25%", "50%", "75%", "100%"],
    },
    Detail {
        label: "Texture streaming memory", key: "VICTORY_TITLE_TEX_POOL_MB", inherit: false,
        help: "Set how much memory the game can keep for streamed textures. More space can reduce reloads but increases memory use. Auto keeps the runtime default.",
        values: &["", "3600", "3977", "4400"], labels: &["Auto", "3600 MB", "3977 MB", "4400 MB"],
    },
    Detail {
        label: "Shader preparation", key: "VICTORY_SHADER_PROGRESS", inherit: false,
        help: "Show completed and discovered shader and pipeline jobs while work is pending. Drawing the line adds a small overlay cost.",
        values: &["", "0"], labels: &["On", "Off"],
    },
];

fn same_setting(a: &str, b: &str) -> bool {
    let normalized = |c: &u8| *c != b'_';
    a.trim().bytes().filter(normalized).map(|c| c.to_ascii_lowercase())
        .eq(b.trim().bytes().filter(normalized).map(|c| c.to_ascii_lowercase()))
}

pub(super) fn parse_details(text: &str) -> BTreeMap<String, String> {
    text.split(',').filter_map(|entry| {
        let (key, value) = entry.split_once('=')?;
        let detail = DETAILS.iter().find(|d| d.inherit && same_setting(key, d.key))?;
        let value = value.trim();
        detail.values.contains(&value).then(|| (detail.key.to_owned(), value.to_owned()))
    }).collect()
}

pub(super) fn apply_details(details: &BTreeMap<String, String>, env: &mut BTreeMap<String, String>) {
    if details.is_empty() { return; }
    let mut quality: Vec<_> = env.get("VICTORY_TITLE_QUALITY").into_iter().flat_map(|spec| spec.split(','))
        .filter(|s| !s.is_empty() && !s.split_once('=').is_some_and(|(k, _)| details.keys().any(|d| same_setting(k, d))))
        .map(str::to_owned).collect();
    for (key, value) in details {
        if key == "VICTORY_FSR_SHARPNESS" {
            env.insert(key.clone(), value.clone());
        } else {
            quality.push(format!("{key}={value}"));
        }
    }
    if !quality.is_empty() {
        env.insert("VICTORY_TITLE_QUALITY".to_owned(), quality.join(","));
    }
}

impl Detail {
    pub(super) fn values(&self, c: &Choices) -> (Vec<String>, usize) {
        let baseline = extra(&c.extra);
        let mut labels: Vec<_> = self.labels.iter().map(|s| (*s).to_owned()).collect();
        if self.inherit {
            let value = baseline.get(self.key).map(String::as_str).or_else(||
                baseline.get("VICTORY_TITLE_QUALITY")?.split(',').rev().filter_map(|s| s.split_once('='))
                    .find(|(k, _)| same_setting(k, self.key)).map(|(_, v)| v.trim()));
            let inherited = value.map_or_else(|| "Profile (game default)".to_owned(), |v| {
                let label = self.values.iter().position(|s| *s == v).map_or(v, |i| self.labels[i]);
                format!("Profile ({label})")
            });
            labels.insert(0, inherited);
            let at = c.details.get(self.key).and_then(|v| self.values.iter().position(|s| *s == v.as_str())).map_or(0, |i| i + 1);
            return (labels, at);
        }
        let value = baseline.get(self.key).map_or("", String::as_str);
        let at = self.values.iter().position(|v| *v == value).unwrap_or_else(|| {
            if self.key == "VICTORY_SHADER_PROGRESS" { return 0; }
            labels.push(format!("Custom ({value} MB)"));
            labels.len() - 1
        });
        (labels, at)
    }

    pub(super) fn choose(&self, c: &mut Choices, at: usize) {
        if self.inherit {
            if let Some(value) = at.checked_sub(1).and_then(|n| self.values.get(n)) {
                c.details.insert(self.key.to_owned(), (*value).to_owned());
            } else {
                c.details.remove(self.key);
            }
        } else if let Some(&v) = self.values.get(at) {
            set_extra(c, self.key, (!v.is_empty()).then_some(v));
        }
    }
}

pub(super) fn set_extra(c: &mut Choices, name: &str, value: Option<&str>) {
    let mut parts: Vec<_> = c.extra.split([';', '\n']).map(str::trim).filter(|s| !s.is_empty())
        .filter(|s| !s.split_once('=').is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case(name)))
        .map(str::to_owned).collect();
    if let Some(value) = value { parts.push(format!("{name}={value}")); }
    c.extra = parts.join("; ");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_title_choice_is_accepted_by_the_loader() {
        for d in DETAILS.iter().filter(|d| d.inherit && !d.key.starts_with("VICTORY_")) {
            for value in d.values {
                let spec = format!("{}={value}", d.key);
                assert!(victory_loader::title_quality::parse(&spec).is_ok(), "{spec}");
            }
        }
    }
}
