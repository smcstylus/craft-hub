// Craft Hub – interface translation catalogs (English and Romanian).
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Craft Hub interface translation, independently implemented for the Craft TSV format.
//!
//! Format reference: <https://github.com/storytold/wordcraft/tree/main/crates/ui-egui/src/i18n>.
//! English source text is the lookup key. Only visible UI text is translated;
//! application IDs, paths, protocol messages, and user content remain data.
//!
//! Both catalogs are embedded and checked at compile time for complete key and
//! placeholder parity. See `i18n/README.md` for the translation workflow.
//! Call `set_current(Language::from_pref(&load_preference()?))` on the UI thread.
//! Worker threads must receive that language explicitly and call `set_current`.

use anyhow::{Context, Result, bail, ensure};
#[cfg(not(target_arch = "wasm32"))]
use fs2::FileExt;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::{Map, Value};
use std::cell::Cell;
use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::ffi::OsStr;
#[cfg(not(target_arch = "wasm32"))]
use std::fs::{self, File, OpenOptions};
#[cfg(not(target_arch = "wasm32"))]
use std::io::{Read, Write};
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

#[path = "i18n/validation.rs"]
mod validation;

/// The persisted preference for following the operating system's language.
pub const AUTO: &str = "auto";

const EN: &str = include_str!("i18n/en.tsv");
const RO: &str = include_str!("i18n/ro.tsv");
#[cfg(not(target_arch = "wasm32"))]
const MAX_SETTINGS: u64 = 1024 * 1024;

// An incomplete or malformed translation is a compilation error, even when
// tests are not run. English must be an identity catalog, and Romanian complete.
const _: () = validation::validate_pair(EN, RO);

/// Supported UI languages. `auto` is a preference, not a third language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Language {
    #[default]
    English,
    Romanian,
}

impl Language {
    pub const EN: Self = Self::English;
    pub const RO: Self = Self::Romanian;

    pub const fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Romanian => "ro",
        }
    }

    /// The language's name in that language, suitable for the language selector.
    pub const fn name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Romanian => "Română",
        }
    }

    /// A registered preference, or the system language for `auto` and unknown
    /// values from a newer application version. Unsupported system locales use English.
    pub fn from_pref(preference: &str) -> Self {
        match normalize_preference(preference) {
            Some("en") => Self::EN,
            Some("ro") => Self::RO,
            _ => system_language(),
        }
    }

    pub fn all() -> impl ExactSizeIterator<Item = Self> + DoubleEndedIterator {
        [Self::EN, Self::RO].into_iter()
    }

    fn catalog(self) -> &'static Catalog {
        static ENGLISH: OnceLock<Catalog> = OnceLock::new();
        static ROMANIAN: OnceLock<Catalog> = OnceLock::new();
        let (catalog, text) = match self {
            Self::English => (&ENGLISH, EN),
            Self::Romanian => (&ROMANIAN, RO),
        };
        // Compilation already checked the embedded data. Runtime parsing also
        // skips invalid rows, which keeps independently tested parser inputs safe.
        catalog.get_or_init(|| parse_catalog(text).0)
    }
}

thread_local! {
    static CURRENT: Cell<Language> = const { Cell::new(Language::English) };
}

/// Sets the language only for the calling thread; does not write settings.
pub fn set_current(language: Language) {
    CURRENT.set(language);
}

/// Capture this value before spawning a UI worker, then set it on that worker.
pub fn current() -> Language {
    CURRENT.get()
}

/// Translate a source key in the calling thread's language, or return it unchanged.
pub fn t(source: &str) -> &str {
    tr(current(), source)
}

/// Translate explicitly without changing any thread's current language.
pub fn tr(language: Language, source: &str) -> &str {
    language
        .catalog()
        .get(source)
        .map_or(source, String::as_str)
}

/// Whether the exact English source key is in the canonical catalog.
pub fn has_key(source: &str) -> bool {
    Language::English.catalog().contains_key(source)
}

/// Look up the English template, then fill named placeholders in one pass.
/// Unknown placeholders and malformed caller templates are preserved. Inserted
/// data is never interpreted as another template, even if it contains braces.
pub fn tf(source: &str, arguments: &[(&str, &str)]) -> String {
    fill(t(source), arguments)
}

fn fill(template: &str, arguments: &[(&str, &str)]) -> String {
    let mut output = String::with_capacity(template.len());
    let bytes = template.as_bytes();
    let mut cursor = 0;
    let mut copied = 0;
    while cursor < bytes.len() {
        if bytes[cursor] != b'{' {
            cursor += 1;
            continue;
        }
        let Some(relative_end) = template[cursor + 1..].find('}') else {
            break;
        };
        let end = cursor + 1 + relative_end;
        let name = &template[cursor + 1..end];
        if valid_name(name)
            && let Some((_, value)) = arguments.iter().find(|(key, _)| *key == name)
        {
            output.push_str(&template[copied..cursor]);
            output.push_str(value);
            copied = end + 1;
        }
        cursor = end + 1;
    }
    output.push_str(&template[copied..]);
    output
}

fn normalize_preference(preference: &str) -> Option<&'static str> {
    let preference = preference.trim();
    if preference.eq_ignore_ascii_case(AUTO) {
        return Some(AUTO);
    }
    Language::all()
        .find(|language| preference.eq_ignore_ascii_case(language.code()))
        .map(Language::code)
}

fn language_from_locale(locale: &str) -> Option<Language> {
    let tag = locale.trim().split(['.', '@']).next()?;
    let primary = tag.split(['-', '_']).next()?;
    if primary.eq_ignore_ascii_case("c") || primary.eq_ignore_ascii_case("posix") {
        return Some(Language::English);
    }
    Language::all().find(|language| primary.eq_ignore_ascii_case(language.code()))
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_environment(values: [Option<&str>; 4]) -> Language {
    // An explicitly chosen LC_* category takes precedence, including C/POSIX
    // and unsupported locales. LANGUAGE supports a colon-separated preference list.
    for (index, value) in values.into_iter().enumerate() {
        let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
            continue;
        };
        if index == 2 {
            if let Some(language) = value.split(':').find_map(language_from_locale) {
                return language;
            }
            continue;
        }
        return language_from_locale(value).unwrap_or(Language::English);
    }
    Language::English
}

#[cfg(not(target_arch = "wasm32"))]
fn system_language() -> Language {
    static SYSTEM: OnceLock<Language> = OnceLock::new();
    *SYSTEM.get_or_init(|| {
        let values =
            ["LC_ALL", "LC_MESSAGES", "LANGUAGE", "LANG"].map(|key| std::env::var(key).ok());
        resolve_environment(values.each_ref().map(|value| value.as_deref()))
    })
}

#[cfg(target_arch = "wasm32")]
fn system_language() -> Language {
    eframe::web_sys::window()
        .and_then(|w| w.navigator().language())
        .as_deref()
        .and_then(language_from_locale)
        .unwrap_or(Language::EN)
}

type Catalog = BTreeMap<String, String>;

fn decode_field(field: &str) -> Result<String> {
    let mut decoded = String::with_capacity(field.len());
    let mut pending_escape = false;
    for character in field.chars() {
        if pending_escape {
            decoded.push(match character {
                'n' => '\n',
                't' => '\t',
                '\\' => '\\',
                _ => bail!("Unknown TSV escape; only \\n, \\t and \\\\ are supported"),
            });
            pending_escape = false;
        } else if character == '\\' {
            pending_escape = true;
        } else {
            ensure!(
                !character.is_control(),
                "Unescaped control character in TSV field"
            );
            decoded.push(character);
        }
    }
    ensure!(!pending_escape, "Trailing backslash in TSV field");
    Ok(decoded)
}

fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z' | b'A'..=b'Z' | b'_'))
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn placeholders(template: &str) -> Result<BTreeMap<&str, usize>> {
    let mut result = BTreeMap::new();
    let mut opening = None;
    for (index, character) in template.char_indices() {
        match character {
            '{' => {
                ensure!(opening.is_none(), "Nested placeholder braces");
                opening = Some(index + 1);
            }
            '}' => {
                let start = opening
                    .take()
                    .context("Unmatched closing placeholder brace")?;
                let name = &template[start..index];
                ensure!(
                    valid_name(name),
                    "Placeholder must have an ASCII identifier name"
                );
                *result.entry(name).or_default() += 1;
            }
            _ => {}
        }
    }
    ensure!(opening.is_none(), "Unclosed placeholder brace");
    Ok(result)
}

fn parse_row(line: &str) -> Result<(String, String)> {
    let fields: Vec<_> = line.split('\t').collect();
    ensure!(
        fields.len() == 3,
        "Expected context<TAB>source<TAB>translation"
    );
    ensure!(
        fields[0].is_empty(),
        "Contexts must be empty for source-key UI lookup"
    );
    let source = decode_field(fields[1])?;
    let translation = decode_field(fields[2])?;
    ensure!(
        !source.is_empty() && !translation.is_empty(),
        "Empty source or translation"
    );
    ensure!(
        placeholders(&source)? == placeholders(&translation)?,
        "Placeholder names or counts differ"
    );
    ensure!(
        source.ends_with('…') == translation.ends_with('…'),
        "Trailing ellipsis differs"
    );
    Ok((source, translation))
}

fn parse_catalog(text: &str) -> (Catalog, Vec<String>) {
    let mut catalog = Catalog::new();
    let mut errors = Vec::new();
    for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let result = parse_row(line).and_then(|(source, translation)| {
            ensure!(
                !catalog.contains_key(&source),
                "Duplicate English source key"
            );
            catalog.insert(source, translation);
            Ok(())
        });
        if let Err(error) = result {
            errors.push(format!("line {}: {error:#}", index + 1));
        }
    }
    (catalog, errors)
}

/// Read `language` from the scoped settings file. A missing file/key is `auto`.
/// Malformed files/types return errors and are never silently overwritten.
#[cfg(not(target_arch = "wasm32"))]
pub fn load_preference() -> Result<String> {
    load_at(&settings_path()?)
}

/// Persist `auto`, `en`, or `ro` (case-insensitive), preserving all other JSON
/// keys. Uses an advisory lock and an atomic replacement in the same directory.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_preference(preference: &str) -> Result<()> {
    save_at(&settings_path()?, preference)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn settings_path() -> Result<PathBuf> {
    config_path(
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        dirs::home_dir().as_deref(),
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn config_path(xdg: Option<&OsStr>, home: Option<&Path>) -> Result<PathBuf> {
    // XDG requires absolute paths. Ignore an invalid relative setting instead
    // of writing into the application's current working directory.
    let base = match xdg.map(Path::new).filter(|path| path.is_absolute()) {
        Some(path) => path.to_owned(),
        None => home
            .context("Cannot locate the user's configuration directory")?
            .join(".config"),
    };
    ensure!(
        base.is_absolute() && !base.components().any(|c| matches!(c, Component::ParentDir)),
        "Unsafe configuration directory"
    );
    Ok(base.join("craft-hub/settings.json"))
}

#[cfg(not(target_arch = "wasm32"))]
fn check_path(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "Settings path must be absolute");
    let mut current = PathBuf::new();
    for component in path.components() {
        ensure!(
            !matches!(component, Component::ParentDir),
            "Settings path contains traversal"
        );
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) => ensure!(
                !metadata.file_type().is_symlink(),
                "Refusing a symlink in settings path: {}",
                current.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("Inspect settings path"),
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read_settings(path: &Path) -> Result<Map<String, Value>> {
    check_path(path)?;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(error) => return Err(error).context("Inspect Craft Hub settings"),
    };
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_SETTINGS,
        "Settings must be a regular file of at most 1 MiB"
    );
    let file = File::open(path).context("Open Craft Hub settings")?;
    ensure!(
        file.metadata()?.is_file(),
        "Settings are not a regular file"
    );
    let mut bytes = Vec::new();
    file.take(MAX_SETTINGS + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_SETTINGS,
        "Craft Hub settings exceed 1 MiB"
    );
    let value: Value = serde_json::from_slice(&bytes)
        .context("Invalid Craft Hub settings JSON; file left unchanged")?;
    match value {
        Value::Object(object) => Ok(object),
        _ => bail!("Craft Hub settings must be a JSON object"),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn load_at(path: &Path) -> Result<String> {
    let settings = read_settings(path)?;
    match settings.get("language") {
        None => Ok(AUTO.to_owned()),
        Some(Value::String(preference)) => Ok(normalize_preference(preference)
            .unwrap_or(preference)
            .to_owned()),
        Some(_) => bail!("Craft Hub language preference must be a string"),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn save_at(path: &Path, preference: &str) -> Result<()> {
    let preference = normalize_preference(preference)
        .context("Unsupported UI language; choose auto, en or ro")?;
    save_setting_at(path, "language", Value::String(preference.to_owned()))
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn save_setting_at(path: &Path, key: &str, value: Value) -> Result<()> {
    check_path(path)?;
    let parent = path.parent().context("Missing settings directory")?;
    fs::create_dir_all(parent)?;
    check_path(parent)?;
    let lock_path = parent.join(".settings.lock");
    check_path(&lock_path)?;
    if let Ok(metadata) = fs::symlink_metadata(&lock_path) {
        ensure!(metadata.is_file(), "Settings lock is not a regular file");
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options.open(&lock_path).context("Open settings lock")?;
    FileExt::try_lock_exclusive(&lock)
        .context("Another Craft Hub settings update is in progress")?;
    let mut settings = read_settings(path)?;
    settings.insert(key.to_owned(), value);
    let bytes = serde_json::to_vec_pretty(&settings)?;
    ensure!(
        (bytes.len() as u64) < MAX_SETTINGS,
        "Craft Hub settings exceed 1 MiB"
    );
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(&bytes)?;
    staged.write_all(b"\n")?;
    staged.as_file().sync_all()?;
    check_path(path)?;
    staged
        .persist(path)
        .map_err(|error| error.error)
        .context("Atomically save Craft Hub settings")?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
#[path = "i18n/tests.rs"]
mod tests;
