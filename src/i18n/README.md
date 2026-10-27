# Interface translation workflow

Craft Hub currently supports English and Romanian only. English UI text is the
lookup key. This module independently implements the TSV format used by the
[Craft applications](https://github.com/storytold/wordcraft/tree/main/crates/ui-egui/src/i18n).
No upstream translation catalog or implementation has been copied.

## Changing visible UI text

1. Add or update the English source literal in the UI and wrap it in `t(...)`.
   For text containing values, use `tf("Installed {app}", &[("app", name)])`.
2. Add or update the same source in `en.tsv`. Its third column must be
   identical to its English source column.
3. Add or update that exact source in `ro.tsv`, with a complete Romanian
   translation. Remove obsolete keys from both files together.
4. Keep every `{name}` placeholder with the same spelling and occurrence count.
   Translators may reorder placeholders. A trailing `…` must stay a trailing `…`.
5. Run `cargo test i18n::` and the UI source-coverage checks. `has_key(source)`
   checks the canonical English catalog. Both catalogs are also validated during
   compilation, so missing rows or mismatched placeholders prevent a build.

Each non-comment line has three columns separated by literal tab characters:

```text
context<TAB>English source<TAB>translation
```

The context column must be empty, so each entry starts with a tab. Within a field,
write `\n` for a newline, `\t` for a tab, and `\\` for a literal backslash. Other
escapes, empty translations, duplicate source keys, malformed placeholders, and
unknown context values are errors. Comments start with `#`; blank lines are
ignored. Do not change leading or trailing spaces in source keys.

Braces denote named placeholders with ASCII identifier names, such as `{app}` or
`{font_count}`. Inserted argument values are copied once and never interpreted as
templates. A filename containing `{count}` therefore remains unchanged when
inserted into another placeholder. Missing arguments remain visible as `{name}`.

## UI integration

The language selector lists `Language::all()`, with `code()` as the persisted
value and `name()` as the native display name. The separate `AUTO` value follows
the system locale. Supported locale tags include `ro_RO.UTF-8`, `ro-MD`, and
`en-US`. Locale precedence is `LC_ALL`, `LC_MESSAGES`, `LANGUAGE`, then `LANG`.
An explicitly selected unsupported locale uses English. `LANGUAGE` may contain a
colon-separated preference list. Unknown saved preferences follow the system,
which permits forward compatibility without rewriting unknown settings.

At startup, read `load_preference()` and pass the result to
`Language::from_pref()`, then call `set_current()` on the UI thread. Handle load
errors visibly and use `AUTO` as the application's fallback. On a user selection,
call `save_preference()` and update the UI thread's current language. Persistence
does not itself change any thread's language.

The current language is thread-local. Capture `current()` before creating a
worker and call `set_current(captured_language)` inside that worker if it formats
UI progress messages. `tr(language, source)` performs an explicit lookup without
changing thread state. Translate only presentation text: keep IDs, paths, user
content, protocol values, CLI arguments, and stored filter values stable.

## Preferences and verification

Only the `language` key in `~/.config/craft-hub/settings.json` is changed. An
absolute `XDG_CONFIG_HOME` overrides `~/.config`; a relative value is ignored.
Writes preserve other JSON keys and use an advisory lock plus atomic replacement.
Malformed JSON, invalid types, oversized files, and symlinked storage are rejected.
An absent file or language key means `auto`.

Settings tests use temporary paths, and locale tests inject values into the pure
resolver. Tests must not mutate the developer's language environment or settings.
All repository documentation, including this workflow, is written in English.
