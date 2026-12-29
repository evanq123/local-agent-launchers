use std::fs;

use harness_core::cloud::CloudPolicy;
use harness_core::config::{EndpointConfig, ModelDefaults};
use harness_core::discovery::ModelInfo;
use harness_core::paths::HarnessPaths;
use dsh_harness::{configure, native_selection};

#[test]
fn dsh_preserves_external_orca_hooks_and_writes_clean_managed_blocks() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let home = paths.harness_home("dsh");
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("cordis.patch.yml"),
        "# >>> orca-managed-dsh-hooks >>>\n- id: orca-hook\n# <<< orca-managed-dsh-hooks <<<\n",
    )
    .unwrap();

    let m = ModelInfo::synthetic("qwen3:32b", &ModelDefaults::default(), &[]);
    let ep = EndpointConfig {
        headers: [("X-Workload".into(), "interactive".into())].into(),
        name: "ollama".into(),
        base_url: "http://127.0.0.1:11434/v1".into(),
        ..Default::default()
    };

    configure(&home, &[m], Some("qwen3:32b"), None, &ep, &CloudPolicy::default()).unwrap();
    assert_eq!(native_selection(&home).as_deref(), Some("qwen3:32b"));

    let patch = fs::read_to_string(home.join("cordis.patch.yml")).unwrap();
    assert!(patch.contains("orca-managed-dsh-hooks"));
    assert!(patch.contains("X-Workload: interactive"));
    assert!(patch.contains("llm-harnesses-managed-dsh"));
    assert!(!patch.contains("llmctl"));
    assert!(patch.contains("http://127.0.0.1:11434/v1"));
}

#[test]
fn dsh_declines_a_conflicting_or_malformed_profile_before_editing_other_files() {
    let t = tempfile::tempdir().unwrap();
    let home = t.path();
    let main = home.join("cordis.patch.yml");
    let web = home.join("profiles/web/cordis.patch.yml");
    fs::create_dir_all(web.parent().unwrap()).unwrap();
    fs::write(&main, "- id: external\n").unwrap();
    for profile in ["[", "# <<< llm-harnesses-managed-dsh-web <<<\n",
        "- id: llm-pi-ai\n  config:\n    providers:\n      other: {}\n"] {
        fs::write(&web, profile).unwrap();
        assert!(configure(home, &[], None, None, &Default::default(), &Default::default()).is_err());
        assert_eq!(fs::read_to_string(&main).unwrap(), "- id: external\n");
        assert_eq!(fs::read_to_string(&web).unwrap(), profile);
    }
}
