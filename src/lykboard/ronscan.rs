//! Just enough of RON's shape to find, cut out and edit one field of a config text while every
//! other byte (comments, spacing, the owner's layout) stays as it was.
//!
//! The `lykboard` block is the board's own settings file, in the board's RON dialect: keymux
//! hands it to the board's tool as text, so it is never parsed into keymux's types. This finds
//! where values begin and end: strings (with escapes), raw strings, characters (`'ə'`), `//`
//! and nested `/* */` comments, brackets of all three kinds, and named values (`MT(KC_A,
//! KC_LGUI)`, `Some((...))`).

/// A byte range of the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    #[must_use]
    pub fn of<'a>(&self, text: &'a str) -> &'a str {
        &text[self.start..self.end]
    }
}

/// One `name: value` of a struct, or `key: value` of a map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The field's name, or the map key as written (a string with its quotes)
    pub key: Span,
    pub value: Span,
    /// Just past the entry's comma, or the value's end when it has none
    pub end: usize,
}

/// The 1-based line of a byte offset.
#[must_use]
pub fn line_of(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())].matches('\n').count() + 1
}

fn error(text: &str, at: usize, what: &str) -> String {
    format!("line {}: {what}", line_of(text, at))
}

/// Past whitespace and comments from `at`.
pub fn skip_blank(text: &str, mut at: usize) -> Result<usize, String> {
    let bytes = text.as_bytes();
    loop {
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        if bytes[at..].starts_with(b"//") {
            while at < bytes.len() && bytes[at] != b'\n' {
                at += 1;
            }
        } else if bytes[at..].starts_with(b"/*") {
            let start = at;
            let mut depth = 0usize;
            loop {
                if at >= bytes.len() {
                    return Err(error(text, start, "a /* comment is not closed"));
                }
                if bytes[at..].starts_with(b"/*") {
                    depth += 1;
                    at += 2;
                } else if bytes[at..].starts_with(b"*/") {
                    depth -= 1;
                    at += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    at += 1;
                }
            }
        } else {
            return Ok(at);
        }
    }
}

/// Past a string, raw string or character starting at `at`.
fn skip_quoted(text: &str, at: usize) -> Result<usize, String> {
    let bytes = text.as_bytes();
    match bytes[at] {
        b'"' => {
            let mut i = at + 1;
            while i < bytes.len() {
                match bytes[i] {
                    b'\\' => i += 2,
                    b'"' => return Ok(i + 1),
                    _ => i += 1,
                }
            }
            Err(error(text, at, "a string is not closed"))
        }
        b'\'' => {
            let mut i = at + 1;
            while i < bytes.len() {
                match bytes[i] {
                    b'\\' => i += 2,
                    b'\'' => return Ok(i + 1),
                    b'\n' => break,
                    _ => i += 1,
                }
            }
            Err(error(text, at, "a character is not closed"))
        }
        b'r' => {
            // r"..." or r#"..."#
            let mut i = at + 1;
            let mut hashes = 0;
            while bytes.get(i) == Some(&b'#') {
                hashes += 1;
                i += 1;
            }
            if bytes.get(i) != Some(&b'"') {
                return Err(error(text, at, "not a raw string"));
            }
            let close: Vec<u8> = std::iter::once(b'"')
                .chain(std::iter::repeat_n(b'#', hashes))
                .collect();
            let body = &bytes[i + 1..];
            body.windows(close.len())
                .position(|w| w == close.as_slice())
                .map(|p| i + 1 + p + close.len())
                .ok_or_else(|| error(text, at, "a raw string is not closed"))
        }
        _ => Ok(at + 1),
    }
}

fn is_raw_string_start(bytes: &[u8], at: usize) -> bool {
    bytes[at] == b'r'
        && (at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_'))
        && matches!(bytes.get(at + 1), Some(b'"' | b'#'))
}

/// Past the bracketed group whose opening bracket is at `open`.
pub fn skip_group(text: &str, open: usize) -> Result<usize, String> {
    let bytes = text.as_bytes();
    let mut stack = vec![bytes[open]];
    let mut at = open + 1;
    while at < bytes.len() {
        at = skip_blank(text, at)?;
        let Some(&byte) = bytes.get(at) else {
            break;
        };
        match byte {
            b'"' | b'\'' => at = skip_quoted(text, at)?,
            b'r' if is_raw_string_start(bytes, at) => at = skip_quoted(text, at)?,
            b'(' | b'[' | b'{' => {
                stack.push(byte);
                at += 1;
            }
            b')' | b']' | b'}' => {
                let want = match stack.pop() {
                    Some(b'(') => b')',
                    Some(b'[') => b']',
                    _ => b'}',
                };
                if byte != want {
                    return Err(error(text, at, "brackets do not match"));
                }
                at += 1;
                if stack.is_empty() {
                    return Ok(at);
                }
            }
            _ => at += text[at..].chars().next().map_or(1, char::len_utf8),
        }
    }
    Err(error(text, open, "a bracket is not closed"))
}

/// Past the value starting at `at` (blanks before it skipped): a quoted value, a group, or a
/// word with an optional group after it (`KC_A`, `12`, `-3`, `MT(KC_A, KC_LGUI)`).
pub fn skip_value(text: &str, at: usize) -> Result<usize, String> {
    let bytes = text.as_bytes();
    let at = skip_blank(text, at)?;
    let Some(&byte) = bytes.get(at) else {
        return Err(error(text, at, "a value is missing"));
    };
    match byte {
        b'"' | b'\'' => skip_quoted(text, at),
        b'r' if is_raw_string_start(bytes, at) => skip_quoted(text, at),
        b'(' | b'[' | b'{' => skip_group(text, at),
        _ => {
            let mut end = at;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric()
                    || matches!(bytes[end], b'_' | b'-' | b'+' | b'.'))
            {
                end += 1;
            }
            if end == at {
                return Err(error(text, at, "a value is missing"));
            }
            let after = skip_blank(text, end)?;
            if bytes.get(after) == Some(&b'(') {
                return skip_group(text, after);
            }
            Ok(end)
        }
    }
}

/// The entries of the struct or map whose opening bracket is at `open`: `name: value` (or
/// `"key": value`, `KEY: value`) up to the closing bracket.
pub fn entries(text: &str, open: usize) -> Result<Vec<Entry>, String> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = open + 1;
    loop {
        at = skip_blank(text, at)?;
        match bytes.get(at) {
            None => return Err(error(text, open, "a bracket is not closed")),
            Some(b')' | b'}') => return Ok(out),
            _ => {}
        }
        let key_start = at;
        let key_end = skip_value(text, at)?;
        let colon = skip_blank(text, key_end)?;
        if bytes.get(colon) != Some(&b':') {
            return Err(error(text, colon, "expected `:`"));
        }
        let value_start = skip_blank(text, colon + 1)?;
        let value_end = skip_value(text, value_start)?;
        let after = skip_blank(text, value_end)?;
        let end = match bytes.get(after) {
            Some(b',') => after + 1,
            Some(b')' | b'}') => value_end,
            _ => return Err(error(text, after, "expected `,`")),
        };
        out.push(Entry {
            key: Span {
                start: key_start,
                end: key_end,
            },
            value: Span {
                start: value_start,
                end: value_end,
            },
            end,
        });
        at = end;
    }
}

/// The opening bracket of the text's top-level struct: past blanks, `#![...]` attributes and
/// an optional struct name.
pub fn root(text: &str) -> Result<usize, String> {
    let bytes = text.as_bytes();
    let mut at = skip_blank(text, 0)?;
    while bytes[at..].starts_with(b"#!") {
        let open = at + 2;
        if bytes.get(open) != Some(&b'[') {
            return Err(error(text, at, "an attribute is not `#![...]`"));
        }
        at = skip_blank(text, skip_group(text, open)?)?;
    }
    while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_') {
        at += 1;
    }
    at = skip_blank(text, at)?;
    if bytes.get(at) != Some(&b'(') {
        return Err(error(text, at, "the config is not one `( ... )`"));
    }
    Ok(at)
}

/// The entry named `name` among `entries`.
#[must_use]
pub fn find<'a>(text: &str, entries: &'a [Entry], name: &str) -> Option<&'a Entry> {
    entries.iter().find(|e| e.key.of(text) == name)
}

/// The text with `entry` cut out, the blank before it (back to the line start) included when
/// it stood on lines of its own.
#[must_use]
pub fn without(text: &str, entry: &Entry) -> String {
    let line_start = text[..entry.key.start].rfind('\n').map_or(0, |n| n + 1);
    let own_line = text[line_start..entry.key.start].trim().is_empty();
    let start = if own_line {
        line_start
    } else {
        entry.key.start
    };
    let mut end = entry.end;
    if own_line {
        // The rest of the line too, if only blanks (and a comment) follow
        let rest_end = text[end..].find('\n').map_or(text.len(), |n| end + n + 1);
        let rest = text[end..rest_end].trim();
        if rest.is_empty() || rest.starts_with("//") {
            end = rest_end;
        }
    }
    format!("{}{}", &text[..start], &text[end..])
}

/// [`without`], and the `//` comment lines just above the entry that explain it (up to a blank
/// line or a `===` section heading).
#[must_use]
pub fn without_explained(text: &str, entry: &Entry) -> String {
    let line_start = text[..entry.key.start].rfind('\n').map_or(0, |n| n + 1);
    if !text[line_start..entry.key.start].trim().is_empty() {
        return without(text, entry);
    }
    let mut start = line_start;
    while start > 0 {
        let above = text[..start - 1].rfind('\n').map_or(0, |n| n + 1);
        let line = text[above..start - 1].trim();
        if !line.starts_with("//") || line.contains("===") {
            break;
        }
        start = above;
    }
    // `without` keeps everything before the entry's own line as it is
    let rest = without(text, entry);
    format!("{}{}", &rest[..start], &rest[line_start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = r##"// header ( with a paren
#![enable(implicit_some)]
(
    a: 1, // a comment with a ' quote
    s: "x)\"y",
    c: ['+', 'ə', '\''],
    r: r#"raw " ) "#,
    m: MT(KC_A, KC_LGUI),
    nested: ( inner: { R1C1: KC_A, "k": Some((x: 1)) } /* a ) */ ),
    last: Off
)"##;

    #[test]
    fn fields_are_found_whatever_they_hold() {
        let open = root(TEXT).unwrap();
        let fields = entries(TEXT, open).unwrap();
        let names: Vec<&str> = fields.iter().map(|f| f.key.of(TEXT)).collect();
        assert_eq!(names, ["a", "s", "c", "r", "m", "nested", "last"]);
        let m = find(TEXT, &fields, "m").unwrap();
        assert_eq!(m.value.of(TEXT), "MT(KC_A, KC_LGUI)");
        let nested = find(TEXT, &fields, "nested").unwrap();
        let inner = entries(TEXT, nested.value.start).unwrap();
        let map = entries(TEXT, inner[0].value.start).unwrap();
        assert_eq!(map[0].key.of(TEXT), "R1C1");
        assert_eq!(map[1].key.of(TEXT), "\"k\"");
        assert_eq!(map[1].value.of(TEXT), "Some((x: 1))");
        assert_eq!(find(TEXT, &fields, "last").unwrap().value.of(TEXT), "Off");
    }

    #[test]
    fn a_field_on_its_own_lines_is_cut_out_cleanly() {
        let open = root(TEXT).unwrap();
        let fields = entries(TEXT, open).unwrap();
        let cut = without(TEXT, find(TEXT, &fields, "nested").unwrap());
        assert!(!cut.contains("nested"));
        assert!(cut.contains("    m: MT(KC_A, KC_LGUI),\n    last: Off\n"));
        let fields = entries(&cut, root(&cut).unwrap()).unwrap();
        assert_eq!(fields.len(), 6);
    }

    #[test]
    fn a_field_goes_with_the_comment_explaining_it() {
        let text = "(\n    // === TIMING ===\n    // how long\n    // to hold\n    a: 1,\n\n    // b's\n    b: 2,\n)";
        let fields = entries(text, 0).unwrap();
        let cut = without_explained(text, &fields[0]);
        assert_eq!(cut, "(\n    // === TIMING ===\n\n    // b's\n    b: 2,\n)");
    }

    #[test]
    fn broken_text_says_where() {
        let text = "(\n  a: (1,\n  b: 2\n";
        let err = entries(text, root(text).unwrap()).unwrap_err();
        assert!(err.starts_with("line 2"), "{err}");
        assert!(root("[1]").is_err());
        let text = "(a 1)";
        assert!(entries(text, 0).unwrap_err().contains("expected `:`"));
    }
}
