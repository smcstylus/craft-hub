// Craft Hub – automatic update-check schedule.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Persisted automatic release-check policy. Checking never installs an update.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Interval {
    #[default]
    #[serde(rename = "1h")]
    Hour,
    #[serde(rename = "6h")]
    SixHours,
    #[serde(rename = "12h")]
    TwelveHours,
    #[serde(rename = "1day")]
    Day,
    #[serde(rename = "1week")]
    Week,
    #[serde(rename = "disabled")]
    Disabled,
}

impl Interval {
    pub const ALL: [Self; 6] = [
        Self::Hour,
        Self::SixHours,
        Self::TwelveHours,
        Self::Day,
        Self::Week,
        Self::Disabled,
    ];

    pub fn seconds(self) -> Option<u64> {
        match self {
            Self::Hour => Some(3600),
            Self::SixHours => Some(6 * 3600),
            Self::TwelveHours => Some(12 * 3600),
            Self::Day => Some(24 * 3600),
            Self::Week => Some(7 * 24 * 3600),
            Self::Disabled => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Hour => "Every hour",
            Self::SixHours => "Every 6 hours",
            Self::TwelveHours => "Every 12 hours",
            Self::Day => "Every day",
            Self::Week => "Every week",
            Self::Disabled => "Disabled",
        }
    }
    pub fn load() -> Result<Self> {
        let settings = crate::i18n::read_settings(&crate::i18n::settings_path()?)?;
        settings
            .get("update_interval")
            .map_or(Ok(Self::default()), |value| {
                serde_json::from_value(value.clone())
                    .context("Invalid automatic update-check interval")
            })
    }
    pub fn save(self) -> Result<()> {
        crate::i18n::save_setting_at(
            &crate::i18n::settings_path()?,
            "update_interval",
            serde_json::to_value(self)?,
        )
    }
}

pub struct Schedule {
    pub interval: Interval,
    next: Option<Instant>,
}
impl Schedule {
    pub fn new(interval: Interval, now: Instant) -> Self {
        let mut schedule = Self {
            interval,
            next: None,
        };
        schedule.restart(now);
        schedule
    }
    pub fn restart(&mut self, now: Instant) {
        self.next = self
            .interval
            .seconds()
            .map(|s| now + Duration::from_secs(s));
    }
    pub fn due(&self, now: Instant) -> bool {
        self.next.is_some_and(|next| now >= next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_intervals_and_disabled_survive_roundtrip() {
        for (interval, expected) in Interval::ALL.into_iter().zip([
            Some(3600),
            Some(21600),
            Some(43200),
            Some(86400),
            Some(604800),
            None,
        ]) {
            assert_eq!(interval.seconds(), expected);
            assert_eq!(
                serde_json::from_str::<Interval>(&serde_json::to_string(&interval).unwrap())
                    .unwrap(),
                interval
            );
            for language in crate::i18n::Language::all() {
                assert!(crate::i18n::has_key(interval.label()));
                assert!(!crate::i18n::tr(language, interval.label()).is_empty());
            }
        }
        assert!(serde_json::from_str::<Interval>("\"2h\"").is_err());
    }
    #[test]
    fn scheduling_coalesces_missed_checks_and_manual_checks_restart_the_clock() {
        let now = Instant::now();
        let mut schedule = Schedule::new(Interval::Hour, now);
        assert!(!schedule.due(now + Duration::from_secs(3599)));
        assert!(schedule.due(now + Duration::from_secs(3600)));
        let much_later = now + Duration::from_secs(3 * 86400);
        assert!(schedule.due(much_later));
        schedule.restart(much_later);
        assert!(!schedule.due(much_later));
        schedule.interval = Interval::Disabled;
        schedule.restart(now);
        assert!(!schedule.due(much_later));
    }
    #[test]
    fn preference_preserves_other_settings_in_a_private_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("settings.json");
        crate::i18n::save_setting_at(&path, "language", serde_json::json!("ro"))?;
        crate::i18n::save_setting_at(&path, "theme", serde_json::json!("dark_green"))?;
        crate::i18n::save_setting_at(&path, "other", serde_json::json!(42))?;
        for interval in Interval::ALL {
            crate::i18n::save_setting_at(
                &path,
                "update_interval",
                serde_json::to_value(interval)?,
            )?;
            let settings = crate::i18n::read_settings(&path)?;
            assert_eq!(settings["language"], "ro");
            assert_eq!(settings["theme"], "dark_green");
            assert_eq!(settings["other"], 42);
            assert_eq!(
                serde_json::from_value::<Interval>(settings["update_interval"].clone())?,
                interval
            );
        }
        Ok(())
    }
}
