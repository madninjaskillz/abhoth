use super::*;
use serde_json::json;

fn store() -> (tempfile::TempDir, OverrideStore) {
    let dir = tempfile::tempdir().unwrap();
    let s = OverrideStore::new(dir.path());
    (dir, s)
}

#[test]
fn the_builtins_are_few_and_each_says_why() {
    let keys: Vec<String> = overridable().into_iter().map(|o| o.key).collect();
    for k in [
        "engine",
        "profile",
        "lmStudio.models",
        "mode",
        "permissions.autoApproveAll",
    ] {
        assert!(keys.contains(&k.to_string()), "{k}");
    }
    assert!(keys.len() <= 10, "only a few settings are overridable");
    assert!(overridable().iter().all(|o| !o.why.is_empty()));
    // a global-only setting is not overridable
    assert!(find("lmStudio.baseUrl").is_none());
    assert!(find("lmStudio.temperature").is_none());
}

#[test]
fn a_feature_registers_its_own_key_once() {
    register(Overridable::new(
        "test.toolSet",
        "Tool set",
        "why",
        "tools",
        Backing::Value,
    ));
    register(Overridable::new(
        "test.toolSet",
        "Tool set (again)",
        "why",
        "tools",
        Backing::Value,
    ));
    let mine: Vec<_> = overridable()
        .into_iter()
        .filter(|o| o.key == "test.toolSet")
        .collect();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].label, "Tool set (again)");
    let (_d, s) = store();
    s.set("p1", "test.toolSet", Some(json!("careful")));
    assert_eq!(s.value("p1", "test.toolSet"), Some(json!("careful")));
    // a registered value is not a config setting: never applied to the session config
    assert!(s.get("p1").applied().is_empty());
}

#[test]
fn set_and_reset_and_the_file_goes_when_empty() {
    let (d, s) = store();
    s.set("p1", "permissions.autoApproveAll", Some(json!(true)));
    s.set("p2", "lmStudio.models", Some(json!(["coder"])));
    let p1 = s.get("p1");
    assert_eq!(
        p1.applied().get("permissions.autoApproveAll"),
        Some(&json!(true))
    );
    assert!(p1.dormant().is_empty());
    s.set("p1", "permissions.autoApproveAll", None);
    assert_eq!(s.get("p1"), ProjectOverrides::default());
    s.remove("p2");
    let text = std::fs::read_to_string(d.path().join("project-overrides.json")).unwrap();
    assert_eq!(text.trim(), "{}");
}

/// A real-shaped file from a build where more was per project: what equals the global value
/// is dropped, what differs stays (under its old key, so that build still reads it) and is
/// listed as dormant; overrides of overridable keys are kept and applied.
#[test]
fn old_project_values_are_settled_against_the_global_ones() {
    let (d, s) = store();
    std::fs::write(
        d.path().join("project-overrides.json"),
        r#"{
          "proj-a1b2": {"settings": {
            "lmStudio.temperature": 0.7,
            "context.autoCompactEnabled": true,
            "lmStudio.timeoutSeconds": 300,
            "permissions.autoApproveReadOnly": false,
            "lmStudio.models": ["qwen-coder-32b"]
          }}
        }"#,
    )
    .unwrap();
    let global = |k: &str| match k {
        "lmStudio.temperature" => Some(json!(0.7000)),
        "context.autoCompactEnabled" => Some(json!(true)),
        "lmStudio.timeoutSeconds" => Some(json!(120)),
        _ => None,
    };
    let p = s.settle("proj-a1b2", global);
    let dormant = p.dormant();
    assert_eq!(
        dormant.keys().collect::<Vec<_>>(),
        ["lmStudio.timeoutSeconds"]
    );
    let applied = p.applied();
    assert_eq!(applied.len(), 2);
    assert_eq!(applied["lmStudio.models"], json!(["qwen-coder-32b"]));
    // still on disk for an older version
    let text = std::fs::read_to_string(d.path().join("project-overrides.json")).unwrap();
    assert!(text.contains("lmStudio.timeoutSeconds"));
    assert!(!text.contains("lmStudio.temperature"));
    // Discard
    s.set("proj-a1b2", "lmStudio.timeoutSeconds", None);
    assert!(s.get("proj-a1b2").dormant().is_empty());
}

#[test]
fn values_compare_as_settings() {
    assert!(same(&json!(1), &json!(1.0)));
    assert!(same(&json!("Plan"), &json!("plan")));
    assert!(same(&json!(["A", "b"]), &json!(["a", "B"])));
    assert!(!same(&json!(["a"]), &json!(["a", "b"])));
    assert!(!same(&json!(true), &json!("true")));
}
