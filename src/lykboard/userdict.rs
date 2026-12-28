//! Writing entries the board made into the owner's own dictionary (`00-user.json`).
//!
//! It is done the way a person would: the file is backed up first (a timestamped copy next to it), an outline it has
//! gets its new text in place, a new one goes after the last entry in the file's own style, and
//! every other byte stays as it was.

use super::ronscan;
use std::path::{Path, PathBuf};

/// The file board entries go into: the first dictionary root's `00-user.json`, or the first
/// root itself when it is a file.
#[must_use]
pub fn path_for(roots: &[PathBuf]) -> Option<PathBuf> {
    let first = roots.first()?;
    if first.is_dir() || !first.exists() && first.extension().is_none() {
        Some(first.join("00-user.json"))
    } else {
        Some(first.clone())
    }
}

/// `text` with each `(outline, translation)` of `entries` written in.
pub fn edit(text: &str, entries: &[(String, String)]) -> Result<String, String> {
    let mut text = if text.trim().is_empty() {
        "{\n}\n".to_string()
    } else {
        text.to_string()
    };
    for (outline, translation) in entries {
        text = edit_one(&text, outline, translation)?;
    }
    Ok(text)
}

fn quoted(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
}

fn edit_one(text: &str, outline: &str, translation: &str) -> Result<String, String> {
    let open = text
        .find('{')
        .ok_or_else(|| "the dictionary is not a JSON object".to_string())?;
    let entries = ronscan::entries(text, open)?;
    let value = quoted(translation);
    for entry in &entries {
        let key: Option<String> = serde_json::from_str(entry.key.of(text)).ok();
        if key.as_deref() == Some(outline) {
            return Ok(format!(
                "{}{}{}",
                &text[..entry.value.start],
                value,
                &text[entry.value.end..]
            ));
        }
    }
    // A new entry, after the last one, spaced as the first one is
    let (indent, separator) = entries.first().map_or_else(
        || ("  ".to_string(), ": ".to_string()),
        |first| {
            let line_start = text[..first.key.start].rfind('\n').map_or(0, |n| n + 1);
            let indent = &text[line_start..first.key.start];
            let indent = if indent.trim().is_empty() {
                indent
            } else {
                " "
            };
            let colon = &text[first.key.end..first.value.start];
            (indent.to_string(), colon.to_string())
        },
    );
    let line = format!("{indent}{}{separator}{value}", quoted(outline));
    let Some(last) = entries.last() else {
        let close = ronscan::skip_group(text, open)? - 1;
        return Ok(format!("{}\n{line}\n{}", &text[..=open], &text[close..]));
    };
    let has_comma = last.end > last.value.end;
    let at = last.value.end;
    let comma = if has_comma { "" } else { "," };
    // After the last entry's comma when it has one
    let after = if has_comma { last.end } else { at };
    Ok(format!(
        "{}{comma}{}\n{line}{}",
        &text[..at],
        &text[at..after],
        &text[after..]
    ))
}

/// Write `entries` into the dictionary at `path`, after backing it up to
/// `<name>.bak-<stamp>` next to it. The backup's path, or `None` when the file did not exist.
pub fn write(
    path: &Path,
    entries: &[(String, String)],
    stamp: &str,
) -> Result<Option<PathBuf>, String> {
    let old = match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let new = edit(old.as_deref().unwrap_or(""), entries)?;
    // Never write what does not read back as a dictionary
    serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&new).map_err(|e| {
        format!(
            "{}: the edit would not be JSON ({e}); left as it was",
            path.display()
        )
    })?;
    let backup = match &old {
        Some(text) => {
            let name = path.file_name().map_or_else(
                || "00-user.json".into(),
                |n| n.to_string_lossy().into_owned(),
            );
            let backup = path.with_file_name(format!("{name}.bak-{stamp}"));
            std::fs::write(&backup, text).map_err(|e| format!("{}: {e}", backup.display()))?;
            crate::steno::setup::hand_to_owner_of_parent(&backup);
            Some(backup)
        }
        None => None,
    };
    let tmp = path.with_extension("json.keymux-tmp");
    std::fs::write(&tmp, &new).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))?;
    crate::steno::setup::hand_to_owner_of_parent(path);
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    #[test]
    fn an_outline_there_gets_its_new_text_in_place() {
        let text = "{\n  \"KAT\": \"cat\",\n  \"TKOG\": \"dog\"\n}\n";
        let out = edit(text, &[("KAT".into(), "kitty".into())]).unwrap();
        assert_eq!(out, "{\n  \"KAT\": \"kitty\",\n  \"TKOG\": \"dog\"\n}\n");
    }

    #[test]
    fn a_new_outline_goes_last_in_the_files_style() {
        let text = "{\n    \"KAT\":\"cat\",\n    \"TKOG\":\"dog\"\n}";
        let out = edit(text, &[("PWEURD".into(), "b\"ird".into())]).unwrap();
        assert_eq!(
            out,
            "{\n    \"KAT\":\"cat\",\n    \"TKOG\":\"dog\",\n    \"PWEURD\":\"b\\\"ird\"\n}"
        );
        // A trailing comma (which keymux reads) stays where it was
        let text = "{\n  \"KAT\": \"cat\",\n}\n";
        let out = edit(text, &[("TKOG".into(), "dog".into())]).unwrap();
        assert_eq!(out, "{\n  \"KAT\": \"cat\",\n  \"TKOG\": \"dog\"\n}\n");
    }

    #[test]
    fn an_empty_or_missing_file_gets_its_first_entry() {
        assert_eq!(
            edit("{}", &[("KAT".into(), "cat".into())]).unwrap(),
            "{\n  \"KAT\": \"cat\"\n}"
        );
        assert_eq!(
            edit("", &[("KAT".into(), "cat".into())]).unwrap(),
            "{\n  \"KAT\": \"cat\"\n}\n"
        );
    }

    #[test]
    fn writing_backs_up_first_and_keeps_the_other_entries_byte_for_byte() {
        let dir = TestDir::new("keymux-lykboard-userdict");
        let path = dir.join("00-user.json");
        let original = "{\n  \"KWRA*UL\": \"{^}\\u00e9\",\n  \"TEFT\": \"test\"\n}\n";
        std::fs::write(&path, original).unwrap();
        let backup = write(
            &path,
            &[("TEFT".into(), "testing".into())],
            "20261227-120000",
        )
        .unwrap()
        .unwrap();
        assert_eq!(backup, dir.join("00-user.json.bak-20261227-120000"));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\n  \"KWRA*UL\": \"{^}\\u00e9\",\n  \"TEFT\": \"testing\"\n}\n"
        );
        assert_eq!(path_for(&[dir.to_path_buf()]), Some(path.clone()));
        // A file that does not parse is left alone
        std::fs::write(&path, "{ \"A\": ").unwrap();
        assert!(write(&path, &[("B".into(), "b".into())], "x").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ \"A\": ");
    }
}
