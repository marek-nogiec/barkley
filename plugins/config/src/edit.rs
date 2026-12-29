//! Changes one value in config.toml, keeping everything else as written.

use std::path::{Path, PathBuf};

use barkley_core::Settings;
use toml_edit::{DocumentMut, Item, Table, Value};

/// Set `keys` (e.g. `["plugin", "audio", "enabled"]`), or remove it with `None`.
pub fn set(src: &str, keys: &[&str], value: Option<Value>) -> Result<String, String> {
    let mut doc: DocumentMut = src.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let (last, tables) = keys.split_last().expect("a key");
    let mut item = doc.as_item_mut();
    for key in tables {
        let table = item.as_table_like_mut().ok_or_else(|| format!("{key} isn't in a table"))?;
        if !table.contains_key(key) {
            if value.is_none() {
                return Ok(src.to_string()); // nothing to remove
            }
            let mut new = Table::new();
            // `[plugin.audio]` alone, without an empty `[plugin]` above it.
            new.set_implicit(true);
            table.insert(key, Item::Table(new));
        }
        item = table.get_mut(key).expect("just added");
    }
    let table = item.as_table_like_mut().ok_or_else(|| format!("{} isn't a table", tables.join(".")))?;
    match value {
        None => {
            table.remove(last);
        }
        Some(mut value) => match table.get_mut(last).and_then(Item::as_value_mut) {
            Some(old) => {
                // Keep the comment after it.
                *value.decor_mut() = old.decor().clone();
                *old = value;
            }
            None => {
                table.insert(last, Item::Value(value));
            }
        },
    }
    let out = doc.to_string();
    Settings::parse(&out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Apply `changes` to the file at `path` in one write. A symlink stays one:
/// the file it points to changes.
pub fn save(path: &Path, changes: Vec<(Vec<&str>, Option<Value>)>) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    let path: PathBuf = path.canonicalize().map_err(fail)?;
    let mut src = std::fs::read_to_string(&path).map_err(fail)?;
    for (keys, value) in changes {
        src = set(&src, &keys, value)?;
    }
    // Whole or not at all: never leaves half a config behind.
    let tmp = path.with_extension(format!("toml.{}.tmp", std::process::id()));
    let written = std::fs::write(&tmp, src)
        .and_then(|()| std::fs::set_permissions(&tmp, std::fs::metadata(&path)?.permissions()))
        .and_then(|()| std::fs::rename(&tmp, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use barkley_core::settings::DEFAULT_CONFIG;

    #[test]
    fn keeps_comments_and_everything_else() {
        let src = "# top\ndefault_plugin = \"mom\" # for now\n\n[hotkey]\n# why\ndouble_cmd = true\n";
        let out = set(src, &["default_plugin"], Some("h".into())).unwrap();
        assert_eq!(out, src.replace("mom", "h"));
        let out = set(src, &["hotkey", "double_cmd"], Some(false.into())).unwrap();
        assert_eq!(out, src.replace("true", "false"));
    }

    #[test]
    fn adds_and_removes_in_the_default_config() {
        let on = set(DEFAULT_CONFIG, &["plugin", "audio", "enabled"], Some(false.into())).unwrap();
        assert!(on.contains("\n[plugin.audio]\nenabled = false\n") && !on.contains("\n[plugin]\n"), "{on}");
        assert_eq!(Settings::parse(&on).unwrap().plugin["audio"].enabled, Some(false));
        let off = set(&on, &["plugin", "audio", "enabled"], None).unwrap();
        assert_eq!(Settings::parse(&off).unwrap().plugin["audio"].enabled, None);
        assert_eq!(set(DEFAULT_CONFIG, &["plugin", "audio", "enabled"], None).unwrap(), DEFAULT_CONFIG);
    }

    #[test]
    fn refuses_a_broken_file_or_a_wrong_value() {
        assert!(set("a = [", &["default_plugin"], Some("h".into())).is_err());
        assert!(set("", &["hotkey", "double_cmd"], Some("yes".into())).is_err());
    }

    #[test]
    fn saves_through_a_symlink() {
        let dir = std::env::temp_dir().join(format!("barkley-config-edit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (real, link) = (dir.join("real.toml"), dir.join("config.toml"));
        std::fs::write(&real, "default_plugin = \"\"\n").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        save(&link, vec![(vec!["default_plugin"], Some("c".into()))]).unwrap();
        assert!(link.is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "default_plugin = \"c\"\n");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "no leftovers");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
