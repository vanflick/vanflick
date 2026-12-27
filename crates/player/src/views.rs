//! Saved views: the table's columns, sort and filter under a name. Saved from the window into the app's data folder
//! (`views/<name>.json`); `view export` copies one into the settings folder (`views.d/<name>.toml`), where it can be
//! committed and shared like bookmarks. Loading looks in the data folder first, then the settings folder.
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The data folder's views: `$<PREFIX>_DATA_DIR/views`.
pub fn dir() -> PathBuf {
    crate::settings::data_dir().join("views")
}

/// A view's name: letters, digits, space, - _ and ., up to 64, not starting with a dot.
pub fn check_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.chars().count() <= 64
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_alphanumeric() || " -_.".contains(c));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "a view's name is letters, digits, spaces, - _ and . (up to 64), not {name:?}"
        ))
    }
}

fn file_stem(name: &str) -> String {
    name.replace(' ', "_")
}

/// Save `view` (the table's `view_json`) under a name, replacing a view of that name.
pub fn save(dir: &Path, name: &str, view: &Value) -> Result<PathBuf, String> {
    check_name(name)?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut v = view.clone();
    v["name"] = json!(name);
    v["saved_unix"] = json!(crate::rows::now_unix());
    let path = dir.join(format!("{}.json", file_stem(name)));
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&v).unwrap_or_default() + "\n").map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// Every saved view: the data folder's, then the settings folder's (`views.toml`, `views.d/*.toml`), each with its
/// source.
pub fn list(data: &Path, settings_dir: &Path) -> Vec<Value> {
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir(data) {
        let mut files: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        files.sort();
        for f in files {
            if let Some(mut v) = std::fs::read_to_string(&f)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            {
                v["source"] = json!(f);
                out.push(v);
            }
        }
    }
    if let Ok(entries) = crate::settings::list(settings_dir, "view") {
        out.extend(entries);
    }
    out
}

/// A view by name: the data folder's, else the settings folder's.
pub fn find(data: &Path, settings_dir: &Path, name: &str) -> Result<Value, String> {
    list(data, settings_dir)
        .into_iter()
        .find(|v| v.get("name").and_then(Value::as_str) == Some(name))
        .ok_or_else(|| format!("no saved view named {name:?}"))
}

/// Remove a view from the data folder (one in the settings folder is the user's file, and stays).
pub fn delete(dir: &Path, name: &str) -> Result<PathBuf, String> {
    check_name(name)?;
    let path = dir.join(format!("{}.json", file_stem(name)));
    std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// Copy a data-folder view into the settings folder as `views.d/<name>.toml` (never over an existing file).
pub fn export(data: &Path, settings_dir: &Path, name: &str) -> Result<PathBuf, String> {
    check_name(name)?;
    let src = data.join(format!("{}.json", file_stem(name)));
    let text = std::fs::read_to_string(&src).map_err(|e| format!("no saved view named {name:?} ({}: {e})", src.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", src.display()))?;
    let mut t = toml::Table::new();
    t.insert("name".into(), toml::Value::String(name.to_string()));
    for k in ["filter", "sort", "columns"] {
        if let Some(x) = v.get(k) {
            let tv = toml::Value::try_from(x).map_err(|e| format!("{k}: {e}"))?;
            t.insert(k.into(), tv);
        }
    }
    let d = settings_dir.join("views.d");
    std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    let path = d.join(format!("{}.toml", file_stem(name)));
    if path.exists() {
        return Err(format!("{} exists already", path.display()));
    }
    let body = format!(
        "# A saved view of the table (columns, sort, filter), exported from the app.\n{}",
        toml::to_string(&t).map_err(|e| e.to_string())?
    );
    std::fs::write(&path, body).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_list_find_export_delete() {
        let root = std::env::temp_dir().join(format!("vf-views-{}-{}", std::process::id(), crate::rows::now_unix()));
        let (data, cfg) = (root.join("views"), root.join("cfg"));
        let v = json!({"columns": [{"field": "title"}, {"field": "views", "width": 90}], "sort": [{"field": "views", "descending": true}], "filter": "length>20m"});
        save(&data, "Long walks", &v).unwrap();
        assert!(save(&data, "../x", &v).is_err());
        assert_eq!(find(&data, &cfg, "Long walks").unwrap()["filter"], "length>20m");
        let p = export(&data, &cfg, "Long walks").unwrap();
        assert!(p.ends_with("views.d/Long_walks.toml"));
        assert!(export(&data, &cfg, "Long walks").is_err(), "never over an existing file");
        delete(&data, "Long walks").unwrap();
        // The exported copy is still found, from the settings folder.
        let f = find(&data, &cfg, "Long walks").unwrap();
        assert_eq!(f["sort"][0]["field"], "views");
        assert_eq!(f["columns"][1]["width"], 90);
        let mut t = crate::table::Table::new();
        t.apply_view(&f).unwrap();
        assert_eq!(t.filter_text(), "length>20m");
        let _ = std::fs::remove_dir_all(root);
    }
}
