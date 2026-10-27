// Craft Hub – release publication-date label.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Shared desktop/browser presentation of the release's publication date.
use crate::{i18n, model::Release};
use chrono::{DateTime, NaiveDate};

pub fn latest(release: &Release) -> String {
    i18n::tf(
        "Latest published: {version} · {date}",
        &[
            ("version", &release.tag),
            ("date", &date(&release.published_at)),
        ],
    )
}

/// Keep the publisher's calendar date, independent of the viewer's timezone.
/// Never substitute the cache/check time when publication metadata is missing.
pub fn date(published_at: &str) -> String {
    let parsed = DateTime::parse_from_rfc3339(published_at)
        .map(|date| date.date_naive())
        .or_else(|_| NaiveDate::parse_from_str(published_at, "%Y-%m-%d"));
    match parsed {
        Ok(date) => date
            .format(match i18n::current() {
                i18n::Language::Romanian => "%d.%m.%Y",
                i18n::Language::English => "%Y-%m-%d",
            })
            .to_string(),
        Err(_) => i18n::t("Date unavailable").into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publication_dates_are_localized_without_timezone_day_shifts() {
        for (language, expected) in [
            (i18n::Language::EN, "2026-10-08"),
            (i18n::Language::RO, "08.10.2026"),
        ] {
            i18n::set_current(language);
            for timestamp in [
                "2026-10-08T00:05:00Z",
                "2026-10-08T00:05:00+03:00",
                "2026-10-08T23:55:00-07:00",
                "2026-10-08",
            ] {
                assert_eq!(date(timestamp), expected);
            }
        }
    }

    #[test]
    fn missing_or_invalid_dates_are_not_invented() {
        for language in i18n::Language::all() {
            i18n::set_current(language);
            for timestamp in [
                "",
                "unknown",
                "🗓️",
                "2026-02-29",
                "2026-13-08",
                "2026-10-08bad",
            ] {
                assert_eq!(date(timestamp), i18n::t("Date unavailable"));
            }
            assert_ne!(date("2024-02-29T12:00:00Z"), i18n::t("Date unavailable"));
        }
    }

    #[test]
    fn latest_label_keeps_the_exact_tag_and_its_own_publication_date() {
        let mut release = Release {
            tag: "v1.2.3-rc.1".into(),
            published_at: "2026-10-08T12:00:00Z".into(),
            prerelease: true,
            name: String::new(),
            notes: String::new(),
            url: String::new(),
            assets: vec![],
        };
        i18n::set_current(i18n::Language::EN);
        assert_eq!(
            latest(&release),
            "Latest published: v1.2.3-rc.1 · 2026-10-08"
        );
        i18n::set_current(i18n::Language::RO);
        assert_eq!(
            latest(&release),
            "Ultima versiune publicată: v1.2.3-rc.1 · 08.10.2026"
        );
        release.published_at.clear();
        assert_eq!(
            latest(&release),
            "Ultima versiune publicată: v1.2.3-rc.1 · Dată indisponibilă"
        );
    }
}
