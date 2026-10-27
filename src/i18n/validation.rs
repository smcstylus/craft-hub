// Craft Hub – compile-time validation of the translation catalogs.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Const validation makes incomplete embedded catalogs a build error. All code
//! here is independent of the runtime parser so its tests can cross-check both.

#[derive(Clone, Copy)]
struct Row {
    source: usize,
    separator: usize,
    end: usize,
    next: usize,
}

const fn equal(
    a: &[u8],
    start_a: usize,
    end_a: usize,
    b: &[u8],
    start_b: usize,
    end_b: usize,
) -> bool {
    if end_a - start_a != end_b - start_b {
        return false;
    }
    let mut offset = 0;
    while start_a + offset < end_a {
        if a[start_a + offset] != b[start_b + offset] {
            return false;
        }
        offset += 1;
    }
    true
}

const fn row(bytes: &[u8], mut position: usize) -> Option<Row> {
    if position == 0 && bytes.len() >= 3 && bytes[0] == 239 && bytes[1] == 187 && bytes[2] == 191 {
        position = 3;
    }
    while position < bytes.len() {
        let start = position;
        while position < bytes.len() && bytes[position] != b'\n' {
            position += 1;
        }
        let next = if position < bytes.len() {
            position + 1
        } else {
            position
        };
        let end = if position > start && bytes[position - 1] == b'\r' {
            position - 1
        } else {
            position
        };
        let mut blank = true;
        let mut scan = start;
        while scan < end {
            if bytes[scan] != b' ' && bytes[scan] != b'\t' {
                blank = false;
            }
            scan += 1;
        }
        position = next;
        if start == end || blank || bytes[start] == b'#' {
            continue;
        }
        assert!(
            bytes[start] == b'\t',
            "i18n: context must be empty and columns must be tab-separated"
        );
        let source = start + 1;
        scan = source;
        while scan < end && bytes[scan] != b'\t' {
            scan += 1;
        }
        let separator = scan;
        assert!(
            separator > source && separator + 1 < end,
            "i18n: source and translation must be nonempty"
        );
        scan += 1;
        while scan < end {
            assert!(
                bytes[scan] != b'\t',
                "i18n: catalog row must have exactly three columns"
            );
            scan += 1;
        }
        validate_field(bytes, source, separator);
        validate_field(bytes, separator + 1, end);
        return Some(Row {
            source,
            separator,
            end,
            next,
        });
    }
    None
}

const fn first_name_byte(byte: u8) -> bool {
    (byte >= b'a' && byte <= b'z') || (byte >= b'A' && byte <= b'Z') || byte == b'_'
}

const fn validate_field(bytes: &[u8], mut position: usize, end: usize) {
    let mut opened = false;
    while position < end {
        let byte = bytes[position];
        assert!(
            byte >= 32 && byte != 127,
            "i18n: unescaped control character"
        );
        assert!(
            byte != 194
                || position + 1 >= end
                || bytes[position + 1] < 128
                || bytes[position + 1] > 159,
            "i18n: Unicode control character"
        );
        if byte == b'\\' {
            assert!(!opened, "i18n: escape inside placeholder name");
            position += 1;
            assert!(position < end, "i18n: trailing backslash");
            assert!(
                bytes[position] == b'n' || bytes[position] == b't' || bytes[position] == b'\\',
                "i18n: unsupported TSV escape"
            );
        } else if byte == b'{' {
            assert!(!opened, "i18n: nested placeholder braces");
            assert!(
                position + 1 < end && first_name_byte(bytes[position + 1]),
                "i18n: placeholder must have an ASCII identifier name"
            );
            opened = true;
        } else if byte == b'}' {
            assert!(opened, "i18n: unmatched placeholder brace");
            opened = false;
        } else if opened {
            assert!(
                first_name_byte(byte) || (byte >= b'0' && byte <= b'9'),
                "i18n: invalid placeholder name"
            );
        }
        position += 1;
    }
    assert!(!opened, "i18n: unclosed placeholder brace");
}

const fn token_count(
    bytes: &[u8],
    start: usize,
    end: usize,
    token: &[u8],
    token_start: usize,
    token_end: usize,
) -> usize {
    let mut count = 0;
    let mut position = start;
    let length = token_end - token_start;
    while position + length <= end {
        if bytes[position] == b'{'
            && equal(
                bytes,
                position,
                position + length,
                token,
                token_start,
                token_end,
            )
        {
            count += 1;
        }
        position += 1;
    }
    count
}

const fn check_tokens(
    bytes: &[u8],
    start: usize,
    end: usize,
    other: &[u8],
    other_start: usize,
    other_end: usize,
) {
    let mut position = start;
    while position < end {
        if bytes[position] == b'{' {
            let token_start = position;
            while position < end && bytes[position] != b'}' {
                position += 1;
            }
            assert!(position < end, "i18n: unclosed placeholder");
            let token_end = position + 1;
            assert!(
                token_count(bytes, start, end, bytes, token_start, token_end)
                    == token_count(other, other_start, other_end, bytes, token_start, token_end),
                "i18n: placeholder names or counts differ"
            );
        }
        position += 1;
    }
}

const fn ellipsis(bytes: &[u8], start: usize, end: usize) -> bool {
    end - start >= 3 && bytes[end - 3] == 226 && bytes[end - 2] == 128 && bytes[end - 1] == 166
}

pub(super) const fn validate_pair(english: &str, romanian: &str) {
    let en = english.as_bytes();
    let ro = romanian.as_bytes();
    // Parse and validate each row once. A fixed bounded index keeps const
    // evaluation inexpensive instead of reparsing entire rows in nested scans.
    let empty = Row {
        source: 0,
        separator: 0,
        end: 0,
        next: 0,
    };
    let mut en_rows = [empty; 2048];
    let mut ro_rows = [empty; 2048];
    let mut en_count = 0;
    let mut position = 0;
    while let Some(entry) = row(en, position) {
        assert!(
            en_count < en_rows.len(),
            "i18n: English catalog exceeds 2048 keys"
        );
        assert!(
            equal(
                en,
                entry.source,
                entry.separator,
                en,
                entry.separator + 1,
                entry.end
            ),
            "i18n: English must translate each source key to itself"
        );
        en_rows[en_count] = entry;
        en_count += 1;
        position = entry.next;
    }
    let mut ro_count = 0;
    position = 0;
    while let Some(entry) = row(ro, position) {
        assert!(
            ro_count < ro_rows.len(),
            "i18n: Romanian catalog exceeds 2048 keys"
        );
        ro_rows[ro_count] = entry;
        check_tokens(
            ro,
            entry.source,
            entry.separator,
            ro,
            entry.separator + 1,
            entry.end,
        );
        check_tokens(
            ro,
            entry.separator + 1,
            entry.end,
            ro,
            entry.source,
            entry.separator,
        );
        assert!(
            ellipsis(ro, entry.source, entry.separator)
                == ellipsis(ro, entry.separator + 1, entry.end),
            "i18n: trailing ellipsis differs"
        );
        ro_count += 1;
        position = entry.next;
    }
    assert!(
        en_count == ro_count,
        "i18n: English and Romanian catalog sizes differ"
    );
    let mut en_index = 0;
    while en_index < en_count {
        let entry = en_rows[en_index];
        let mut matches = 0;
        let mut other_index = 0;
        while other_index < ro_count {
            let other = ro_rows[other_index];
            if equal(
                en,
                entry.source,
                entry.separator,
                ro,
                other.source,
                other.separator,
            ) {
                matches += 1;
            }
            other_index += 1;
        }
        assert!(
            matches == 1,
            "i18n: Romanian must contain every English key exactly once"
        );
        other_index = en_index + 1;
        while other_index < en_count {
            let other = en_rows[other_index];
            assert!(
                !equal(
                    en,
                    entry.source,
                    entry.separator,
                    en,
                    other.source,
                    other.separator
                ),
                "i18n: duplicate English source key"
            );
            other_index += 1;
        }
        en_index += 1;
    }
}
