use toml_edit::{Array, DocumentMut, Item, Table, value};

pub(super) fn codex(input: &str, cache: &str) -> Result<String, String> {
    let mut document = if input.trim().is_empty() {
        DocumentMut::new()
    } else {
        input
            .parse::<DocumentMut>()
            .map_err(|_| "Invalid Codex TOML. Check config.toml before retrying.".to_string())?
    };

    if !document.contains_key("sandbox_workspace_write") {
        document["sandbox_workspace_write"] = Item::Table(Table::new());
    }
    let section = document
        .get_mut("sandbox_workspace_write")
        .and_then(Item::as_table_mut)
        .ok_or_else(|| "Codex config sandbox_workspace_write must be a table".to_string())?;

    match section.get_mut("writable_roots") {
        None => {
            let mut roots = Array::new();
            roots.push(cache);
            section["writable_roots"] = value(roots);
        }
        Some(item) => {
            let roots = item
                .as_array_mut()
                .ok_or_else(|| "Codex config writable_roots must be an array".to_string())?;
            if roots.iter().any(|root| root.as_str().is_none()) {
                return Err("Codex config writable_roots entries must be strings".to_string());
            }
            if roots.iter().any(|root| root.as_str() == Some(cache)) {
                return Ok(input.to_string());
            }
            roots.push(cache);
        }
    }
    Ok(document.to_string())
}

pub(super) fn claude(input: &str, cache: &str) -> Result<String, String> {
    let mut config: serde_json::Value = if input.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(input).map_err(|error| format!("invalid Claude config: {error}"))?
    };
    let root = config
        .as_object_mut()
        .ok_or_else(|| "Claude config must be a JSON object".to_string())?;
    if !root.contains_key("sandbox") {
        root.insert("sandbox".into(), serde_json::json!({}));
    }
    let sandbox = root["sandbox"]
        .as_object_mut()
        .ok_or_else(|| "Claude config sandbox must be an object".to_string())?;
    if !sandbox.contains_key("filesystem") {
        sandbox.insert("filesystem".into(), serde_json::json!({}));
    }
    let filesystem = sandbox["filesystem"]
        .as_object_mut()
        .ok_or_else(|| "Claude config sandbox.filesystem must be an object".to_string())?;
    let roots = filesystem
        .entry("allowWrite")
        .or_insert_with(|| serde_json::json!([]))
        .as_array_mut()
        .ok_or_else(|| {
            "Claude config sandbox.filesystem.allowWrite must be an array".to_string()
        })?;
    if roots.iter().any(|root| !root.is_string()) {
        return Err("Claude config allowWrite entries must be strings".to_string());
    }
    if roots.iter().any(|root| root.as_str() == Some(cache)) {
        return Ok(input.to_string());
    }
    roots.push(serde_json::Value::String(cache.to_string()));
    serde_json::to_string_pretty(&config)
        .map_err(|error| format!("could not serialize Claude config: {error}"))
}

#[cfg(test)]
mod tests {
    use super::{claude, codex};

    #[test]
    fn codex_preserves_settings_and_is_idempotent() {
        let input = "model = 'x'\n\n[sandbox_workspace_write]\nnetwork_access = true\n";
        let once = codex(input, "C:/cache").unwrap();
        assert!(once.contains("model = 'x'"));
        assert!(once.contains("network_access = true"));
        assert!(once.contains("writable_roots = [\"C:/cache\"]"));
        assert_eq!(codex(&once, "C:/cache").unwrap(), once);
    }

    #[test]
    fn codex_rejects_malformed_types() {
        assert!(codex("[sandbox_workspace_write]\nwritable_roots = true", "x").is_err());
        assert!(codex("sandbox_workspace_write = 1", "x").is_err());
    }

    #[test]
    fn claude_preserves_settings_and_is_idempotent() {
        let input = r#"{"theme":"dark","sandbox":{"filesystem":{"allowWrite":["/work"]}}}"#;
        let once = claude(input, "/cache").unwrap();
        assert!(once.contains("\"theme\": \"dark\""));
        assert!(once.contains("/work"));
        assert_eq!(claude(&once, "/cache").unwrap(), once);
    }

    #[test]
    fn claude_rejects_malformed_types() {
        assert!(claude(r#"{"sandbox":false}"#, "x").is_err());
        assert!(claude(r#"{"sandbox":{"filesystem":{"allowWrite":false}}}"#, "x").is_err());
    }
}
