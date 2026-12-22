use assert_cmd::Command;
use tempfile::TempDir;

#[test]
fn exact_search_filters_full_names_before_limits_and_skips_hybrid_fallbacks() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let vex = || {
        let mut cmd = Command::cargo_bin("vex").unwrap();
        cmd.current_dir(root)
            .env("VEX_CACHE_DIR", root.join(".cache"));
        cmd
    };
    std::fs::write(root.join(".vex.toml"), "local_cache = true\n").unwrap();
    let mut source = String::from("def caller_fn():\n    return missing_dependency()\n");
    for i in 0..20 {
        source.push_str(&format!(
            "class DerivedService{i}:\n    pass\nclass Service:\n    pass\n"
        ));
    }
    std::fs::write(root.join("a.py"), source).unwrap();
    std::fs::write(root.join("z.py"), "class Service:\n    pass\n").unwrap();
    vex().arg("index").assert().success();
    std::fs::write(
        root.join(".vex.toml"),
        "local_cache = true\nsemantic = true\n",
    )
    .unwrap();
    for query in ["missing_dependency", "Derived", "Servic", "Servicee"] {
        let response = vex()
            .args([
                "search",
                query,
                "--exact",
                "--no-stale-check",
                "--format",
                "json",
            ])
            .assert()
            .code(1);
        let json: serde_json::Value =
            serde_json::from_slice(&response.get_output().stdout).unwrap();
        assert_eq!(json["results"], serde_json::json!([]));
        assert!(!String::from_utf8_lossy(&response.get_output().stdout).contains("search_hint"));
    }
    let response = vex()
        .args([
            "search",
            "SERVICE",
            "--exact",
            "--limit",
            "1",
            "--include",
            "z.py",
            "--format",
            "json",
        ])
        .assert()
        .success();
    let json: serde_json::Value = serde_json::from_slice(&response.get_output().stdout).unwrap();
    assert_eq!(json["results"][0]["name"], "Service");
    assert_eq!(json["results"][0]["path"], "z.py");
    vex()
        .args(["search", "Servic", "--no-semantic"])
        .assert()
        .success();
}
