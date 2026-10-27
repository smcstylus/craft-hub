// Craft Hub – translation catalog tests.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

use super::*;

#[test]
fn direct_ui_translation_literals_exist_in_the_canonical_catalog() {
    let source = concat!(
        include_str!("../ui.rs"),
        include_str!("../ui/github.rs"),
        include_str!("../ui/settings.rs"),
        include_str!("../release_label.rs"),
        "\n",
        include_str!("../../apps/craft-hub-web/src/browser.rs")
    );
    let mut checked = 0;
    let mut missing = std::collections::BTreeSet::new();
    for function in ["t(", "tf("] {
        for (offset, _) in source.match_indices(function) {
            if offset > 0 {
                let previous = source.as_bytes()[offset - 1];
                if previous.is_ascii_alphanumeric() || previous == b'_' {
                    continue;
                }
            }
            let argument = source[offset + function.len()..].trim_start();
            if !argument.starts_with('"') {
                continue;
            }
            let mut escaped = false;
            let mut end = None;
            for (index, character) in argument.char_indices().skip(1) {
                if escaped {
                    escaped = false;
                } else if character == '\\' {
                    escaped = true;
                } else if character == '"' {
                    end = Some(index + 1);
                    break;
                }
            }
            let literal = &argument[..end.expect("UI translation literal must be closed")];
            let key: String = serde_json::from_str(literal)
                .expect("UI translation keys use ordinary quoted English literals");
            checked += 1;
            if !has_key(&key) {
                missing.insert(key);
            }
        }
    }
    assert!(
        checked > 0,
        "UI source scanning must find translation calls"
    );
    assert!(
        missing.is_empty(),
        "UI literals missing from both catalogs: {missing:#?}"
    );
}

#[test]
fn backend_app_descriptions_categories_and_maturity_have_translations() {
    let root = tempfile::tempdir().unwrap();
    let backend = crate::backend::Backend::at(root.path().to_owned()).unwrap();
    let snapshot = backend.snapshot().unwrap();
    assert!(!snapshot.apps.is_empty());
    for app in snapshot.apps {
        // A category may list several comma-separated names; each is translated.
        let categories = app.category.split(',').map(str::to_owned);
        for (field, source) in [("description", app.description), ("maturity", app.maturity)]
            .into_iter()
            .chain(categories.map(|category| ("category", category)))
        {
            assert!(
                has_key(&source),
                "{} {field} is missing from the catalogs: {source:?}",
                app.id
            );
            assert!(Language::RO.catalog().contains_key(&source));
        }
    }
}

#[test]
fn registered_languages_and_preferences_are_only_english_and_romanian() {
    assert_eq!(
        Language::all().map(Language::code).collect::<Vec<_>>(),
        ["en", "ro"]
    );
    assert_eq!(Language::EN.name(), "English");
    assert_eq!(Language::RO.name(), "Română");
    assert_eq!(Language::from_pref(" EN "), Language::EN);
    assert_eq!(Language::from_pref("RO"), Language::RO);
    assert_eq!(normalize_preference(" AUTO "), Some(AUTO));
    assert_eq!(normalize_preference("de"), None);
    assert_eq!(normalize_preference("fr"), None);
    assert_eq!(normalize_preference("es"), None);
    assert_eq!(
        Language::from_pref("not-supported"),
        Language::from_pref(AUTO)
    );
}

#[test]
fn locale_resolution_handles_regions_encodings_and_english_fallback() {
    for locale in ["ro", "ro_RO.UTF-8", "ro-MD", "RO_ro@latin", " ro-RO "] {
        assert_eq!(language_from_locale(locale), Some(Language::RO));
    }
    for locale in ["en", "en_US.UTF-8", "en-GB", "C", "C.UTF-8", "POSIX"] {
        assert_eq!(language_from_locale(locale), Some(Language::EN));
    }
    assert_eq!(language_from_locale("fr-FR"), None);
    assert_eq!(language_from_locale(""), None);
    assert_eq!(
        resolve_environment([None, None, None, Some("ro_RO.UTF-8")]),
        Language::RO
    );
    assert_eq!(
        resolve_environment([Some("C"), Some("ro"), Some("ro"), Some("ro")]),
        Language::EN
    );
    assert_eq!(
        resolve_environment([Some("fr"), None, None, Some("ro")]),
        Language::EN
    );
    assert_eq!(
        resolve_environment([None, Some("ro"), None, Some("en")]),
        Language::RO
    );
    assert_eq!(
        resolve_environment([Some(""), None, Some("fr:ro:en"), Some("en")]),
        Language::RO
    );
    assert_eq!(
        resolve_environment([None, None, Some("fr:de"), Some("ro")]),
        Language::RO
    );
    assert_eq!(resolve_environment([None, None, None, None]), Language::EN);
}

#[test]
fn bundled_catalogs_are_complete_and_english_is_canonical() {
    let (english, errors) = parse_catalog(EN);
    assert!(errors.is_empty(), "English errors: {errors:?}");
    let (romanian, errors) = parse_catalog(RO);
    assert!(errors.is_empty(), "Romanian errors: {errors:?}");
    assert!(
        !english.is_empty(),
        "The canonical UI catalog must not be empty"
    );
    assert_eq!(
        english.keys().collect::<Vec<_>>(),
        romanian.keys().collect::<Vec<_>>(),
        "RO and EN keys must stay in sync"
    );
    for (source, translation) in &english {
        assert_eq!(source, translation, "English must be an identity catalog");
        assert!(has_key(source));
        assert_eq!(
            placeholders(source).unwrap(),
            placeholders(&romanian[source]).unwrap()
        );
        assert_eq!(tr(Language::EN, source), source);
        assert_eq!(tr(Language::RO, source), romanian[source]);
    }
    validation::validate_pair(EN, RO);
}

#[test]
fn parser_decodes_craft_escapes_without_trimming_source_keys() {
    let data = "\u{feff}# catalog\r\n\t Line\\n{app}\\tC:\\\\fonts… \t Rând\\n{app}\\tC:\\\\fonturi… \r\n\r\n";
    let (catalog, errors) = parse_catalog(data);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(
        catalog[" Line\n{app}\tC:\\fonts… "],
        " Rând\n{app}\tC:\\fonturi… "
    );
    assert_eq!(decode_field(r"literal\\n").unwrap(), r"literal\n");
    assert!(decode_field(r"bad\r").is_err());
    assert!(decode_field("bad\\").is_err());
}

#[test]
fn malformed_rows_are_reported_and_cannot_hide_valid_rows() {
    let data = concat!(
        "\tGood\tBun\n",
        "\tGood\tDuplicat\n",
        "context\tNamed\tContext\n",
        "two\tcolumns\n",
        "\tExtra\tExtra\tcolumn\n",
        "\tEmpty\t\n",
        "\t\tEmpty source\n",
        "\tBad escape\tbad\\r\n",
        "\tRun…\tExecută\n",
        "\tMissing {name}\tLipsește\n",
        "\tBroken {name\tGreșit {name\n",
        "\tAdded\tAdăugat {name}\n",
        "\tRepeated {n} {n}\tRepetat {n}\n",
        "\tNext\tUrmătorul\n",
    );
    let (catalog, errors) = parse_catalog(data);
    assert_eq!(catalog.len(), 2);
    assert_eq!(catalog["Good"], "Bun");
    assert_eq!(catalog["Next"], "Următorul");
    assert_eq!(errors.len(), 12, "{errors:?}");
    assert!(errors.iter().all(|error| error.starts_with("line ")));
}

#[test]
fn placeholder_validation_counts_repetition_and_allows_reordering() {
    assert_eq!(
        placeholders("{app}: {count}/{count}").unwrap(),
        placeholders("{count}/{count} — {app}").unwrap()
    );
    assert_ne!(
        placeholders("{n} {n}").unwrap(),
        placeholders("{n}").unwrap()
    );
    for malformed in [
        "{",
        "}",
        "{}",
        "{{nested}}",
        "{bad-name}",
        "{1}",
        "{na me}",
        "{námé}",
        "{x\n}",
    ] {
        assert!(placeholders(malformed).is_err(), "accepted {malformed:?}");
    }
    assert!(parse_row("\t{app}: {count}\t{count}: {app}").is_ok());
}

#[test]
fn compile_time_validator_rejects_incomplete_or_malformed_pairs() {
    validation::validate_pair(
        "\tOpen {path}…\tOpen {path}…\n",
        "\tOpen {path}…\tDeschide {path}…\n",
    );
    for (english, romanian) in [
        ("\tOpen\tOpen\n", ""),
        ("\tOpen\tOpen\n", "\tOpen\tDeschide\n\tExtra\tExtra\n"),
        ("\tOpen\tOpen\n", "\tOpen\tDeschide\n\tOpen\tDuplicat\n"),
        (
            "\tOpen\tOpen\n\tOpen\tOpen\n",
            "\tOpen\tDeschide\n\tExtra\tExtra\n",
        ),
        ("\tOpen\tNot identity\n", "\tOpen\tDeschide\n"),
        ("\tOpen {n}\tOpen {n}\n", "\tOpen {n}\tDeschide {m}\n"),
        (
            "\tOpen {n} {n}\tOpen {n} {n}\n",
            "\tOpen {n} {n}\tDeschide {n}\n",
        ),
        ("\tOpen\tOpen\n", "\tOpen\tDeschide {n}\n"),
        ("\tOpen…\tOpen…\n", "\tOpen…\tDeschide\n"),
        ("\tOpen\tOpen\n", "\tOpen\tbad\\q\n"),
        ("\tOpen\tOpen\n", "\tOpen\t\n"),
        (
            "\tOpen {x\\n}\tOpen {x\\n}\n",
            "\tOpen {x\\n}\tDeschide {x\\n}\n",
        ),
        ("\tOpen\tOpen\n", "\tOpen\tcontrol\u{0085}\n"),
    ] {
        assert!(
            std::panic::catch_unwind(|| validation::validate_pair(english, romanian)).is_err(),
            "accepted incomplete or malformed catalogs"
        );
    }
}

#[test]
fn formatting_is_one_pass_preserves_unknowns_and_handles_unicode() {
    assert_eq!(
        fill(
            "{file}: {count}",
            &[("file", "draft-{count}.txt"), ("count", "3")]
        ),
        "draft-{count}.txt: 3"
    );
    assert_eq!(
        fill("Șterge {app} și {app}", &[("app", "WordCraft")]),
        "Șterge WordCraft și WordCraft"
    );
    assert_eq!(
        fill("{unknown} {known}", &[("known", "yes")]),
        "{unknown} yes"
    );
    assert_eq!(
        fill("unfinished {known", &[("known", "yes")]),
        "unfinished {known"
    );
    assert_eq!(fill("{{known}}", &[("known", "yes")]), "{{known}}");
    assert_eq!(fill("{n}", &[("n", "first"), ("n", "second")]), "first");
    set_current(Language::EN);
    assert_eq!(
        tf("Uncataloged {name}", &[("name", "{n}")]),
        "Uncataloged {n}"
    );
    assert_eq!(t("Uncataloged key"), "Uncataloged key");
    assert!(!has_key("Uncataloged key"));
}

#[test]
fn current_language_is_thread_local_and_explicit_translation_is_nonmutating() {
    set_current(Language::RO);
    let worker = std::thread::spawn(|| {
        assert_eq!(current(), Language::EN);
        set_current(Language::EN);
        assert_eq!(tr(Language::RO, "unlisted"), "unlisted");
        current()
    });
    assert_eq!(worker.join().unwrap(), Language::EN);
    assert_eq!(current(), Language::RO);
    set_current(Language::EN);
}

#[test]
fn safe_xdg_paths_are_scoped_and_relative_overrides_are_ignored() {
    let home = Path::new("/example/home");
    assert_eq!(
        config_path(None, Some(home)).unwrap(),
        home.join(".config/craft-hub/settings.json")
    );
    assert_eq!(
        config_path(Some(OsStr::new("relative")), Some(home)).unwrap(),
        home.join(".config/craft-hub/settings.json")
    );
    assert_eq!(
        config_path(Some(OsStr::new("/example/config")), Some(home)).unwrap(),
        Path::new("/example/config/craft-hub/settings.json")
    );
    assert!(config_path(Some(OsStr::new("/example/../outside")), Some(home)).is_err());
    assert!(config_path(None, None).is_err());
}

#[test]
fn settings_round_trip_is_isolated_and_preserves_unknown_keys() {
    let root = tempfile::tempdir().unwrap();
    let first = root.path().join("first/craft-hub/settings.json");
    let second = root.path().join("second/craft-hub/settings.json");
    assert_eq!(load_at(&first).unwrap(), AUTO);
    assert!(!first.parent().unwrap().exists());
    save_at(&first, " RO ").unwrap();
    assert_eq!(load_at(&first).unwrap(), "ro");
    assert_eq!(load_at(&second).unwrap(), AUTO);
    fs::write(
        &first,
        br#"{"language":"ro","theme":"light","future":{"enabled":true,"list":[1,"two",null]}}"#,
    )
    .unwrap();
    let before = read_settings(&first).unwrap();
    save_at(&first, "en").unwrap();
    let after = read_settings(&first).unwrap();
    assert_eq!(after["theme"], before["theme"]);
    assert_eq!(after["future"], before["future"]);
    assert_eq!(load_at(&first).unwrap(), "en");
    save_at(&first, "AUTO").unwrap();
    assert_eq!(load_at(&first).unwrap(), AUTO);
    let bytes = fs::read(&first).unwrap();
    assert!(save_at(&first, "de").is_err());
    assert_eq!(fs::read(&first).unwrap(), bytes);
    assert!(!second.exists());
}

#[test]
fn settings_reject_corrupt_documents_without_overwriting_them() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("settings.json");
    for document in ["{broken", "[]", "null"] {
        fs::write(&path, document).unwrap();
        assert!(load_at(&path).is_err());
        assert!(save_at(&path, "ro").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), document);
    }
    fs::write(&path, "{\"language\":42}").unwrap();
    assert!(load_at(&path).is_err());
    // An explicit user selection can repair just a mistyped preference value.
    save_at(&path, "ro").unwrap();
    assert_eq!(load_at(&path).unwrap(), "ro");
    fs::write(&path, "{\"language\":\"future-locale\"}").unwrap();
    assert_eq!(load_at(&path).unwrap(), "future-locale");
    fs::write(&path, vec![b' '; MAX_SETTINGS as usize + 1]).unwrap();
    assert!(load_at(&path).is_err());
    assert!(save_at(&path, "en").is_err());
}

#[test]
fn settings_lock_prevents_a_competing_update() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("settings.json");
    save_at(&path, "en").unwrap();
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.path().join(".settings.lock"))
        .unwrap();
    FileExt::lock_exclusive(&lock).unwrap();
    assert!(save_at(&path, "ro").is_err());
    assert_eq!(load_at(&path).unwrap(), "en");
    drop(lock);
    save_at(&path, "ro").unwrap();
    assert_eq!(load_at(&path).unwrap(), "ro");
}

#[cfg(unix)]
#[test]
fn symlinked_settings_and_parents_are_refused() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("outside.json");
    fs::write(&outside, b"{\"private\":true}").unwrap();
    let linked = root.path().join("settings.json");
    symlink(&outside, &linked).unwrap();
    assert!(load_at(&linked).is_err());
    assert!(save_at(&linked, "ro").is_err());
    assert_eq!(fs::read(&outside).unwrap(), b"{\"private\":true}");
    let directory = root.path().join("real");
    fs::create_dir(&directory).unwrap();
    let alias = root.path().join("alias");
    symlink(&directory, &alias).unwrap();
    assert!(save_at(&alias.join("settings.json"), "ro").is_err());
    assert!(!directory.join("settings.json").exists());
}
