//! Exercise both user-level profile formats without touching the actual home.
use assert_cmd::Command;
use std::path::Path;
use tempfile::TempDir;

fn mcp(root: &Path, action: &str, agent: &str) -> Command {
    let mut cmd = Command::cargo_bin("vex").unwrap();
    cmd.current_dir(root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("CODEX_HOME", root.join("custom codex"))
        .env("GEMINI_CLI_HOME", root.join("custom gemini"))
        .args(["mcp", action, "--agent", agent]);
    cmd
}

#[test]
fn customized_entries_require_force_and_previews_are_isolated() {
    for (agent, path, original) in [
        (
            "codex-cli",
            "custom codex/config.toml",
            r#"# keep this comment
model = "private-model"
[mcp_servers.vex]
command = "custom-command"
enabled = false
tool_timeout_sec = 180
[mcp_servers.sibling.env]
TOKEN = "demo-only-value"
"#,
        ),
        (
            "gemini-cli",
            "custom gemini/.gemini/settings.json",
            r#"{
  "model": {"name": "private-model"},
  "mcpServers": {
    "vex": {"command": "custom-command", "timeout": 180},
    "sibling": {"env": {"TOKEN": "demo-only-value"}}
  }
}"#,
        ),
    ] {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let config = root.join(path);
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, original).unwrap();
        let install = || {
            let mut cmd = mcp(root, "install", agent);
            cmd.args(["--binary-path", "/bin/test-vex-mcp"]);
            cmd
        };
        let skipped = install().assert().success();
        assert!(String::from_utf8_lossy(&skipped.get_output().stdout).contains("--force"));
        assert_eq!(std::fs::read_to_string(&config).unwrap(), original);

        for flags in [
            &["--force", "--dry-run"][..],
            &["--dry-run", "--server-name", "new.server"],
        ] {
            let preview = install().args(flags).assert().success();
            let stdout = String::from_utf8_lossy(&preview.get_output().stdout);
            assert!(stdout.contains("/bin/test-vex-mcp") && stdout.contains("VEX_ROOT"));
            for private in [
                "sibling",
                "demo-only-value",
                "custom-command",
                "private-model",
            ] {
                assert!(!stdout.contains(private));
                assert!(!String::from_utf8_lossy(&preview.get_output().stderr).contains(private));
            }
            assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
        }

        install().arg("--force").assert().success();
        let installed = std::fs::read_to_string(&config).unwrap();
        assert!(installed.contains("/bin/test-vex-mcp") && !installed.contains("custom-command"));
        assert!(installed.contains("private-model") && installed.contains("demo-only-value"));
        let listed = mcp(root, "list", agent).assert().success();
        let stdout = String::from_utf8_lossy(&listed.get_output().stdout);
        assert!(
            stdout.contains("- vex") && stdout.contains("- sibling"),
            "{stdout}"
        );
        mcp(root, "uninstall", agent).assert().success();
        let removed = std::fs::read_to_string(&config).unwrap();
        assert!(!removed.contains("test-vex-mcp"));
        assert!(removed.contains("demo-only-value"));
        assert!(!root.join(".codex/config.toml").exists());
        assert!(!root.join(".gemini/settings.json").exists());
    }
}

#[test]
fn empty_home_overrides_use_default_profiles() {
    let tmp = TempDir::new().unwrap();
    for (agent, relative) in [
        ("codex-cli", ".codex/config.toml"),
        ("gemini-cli", ".gemini/settings.json"),
    ] {
        mcp(tmp.path(), "install", agent)
            .env("CODEX_HOME", "")
            .env("GEMINI_CLI_HOME", "")
            .assert()
            .success();
        assert!(tmp.path().join(relative).is_file());
    }
}

#[test]
fn malformed_toml_does_not_echo_a_sensitive_line() {
    let tmp = TempDir::new().unwrap();
    let config = tmp.path().join("custom codex/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let original = "token = \"demo-only-value\" invalid";
    std::fs::write(&config, original).unwrap();
    let result = mcp(tmp.path(), "install", "codex-cli")
        .arg("--dry-run")
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(stderr.contains("TOML") && !stderr.contains("demo-only-value"));
    assert_eq!(std::fs::read_to_string(config).unwrap(), original);
}

#[test]
fn all_includes_both_clients_without_writing_on_preview() {
    let tmp = TempDir::new().unwrap();
    let result = mcp(tmp.path(), "install", "all")
        .arg("--dry-run")
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&result.get_output().stdout);
    assert!(stdout.contains("Codex CLI") && stdout.contains("Gemini CLI"));
    assert!(!tmp.path().join("custom codex/config.toml").exists());
    assert!(!tmp
        .path()
        .join("custom gemini/.gemini/settings.json")
        .exists());
}

#[cfg(unix)]
#[test]
fn codex_updates_the_symlink_target_in_a_custom_profile() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let profile = root.join("custom codex");
    std::fs::create_dir(&profile).unwrap();
    let target = root.join("dotfile.toml");
    std::fs::write(&target, "model = 'demo'\n").unwrap();
    let config = profile.join("config.toml");
    let relative_target = Path::new("../dotfile.toml");
    std::os::unix::fs::symlink(relative_target, &config).unwrap();

    for action in ["install", "uninstall"] {
        mcp(root, action, "codex-cli").assert().success();
        assert_eq!(config.read_link().unwrap(), relative_target);
        let saved: toml::Table = std::fs::read_to_string(&target).unwrap().parse().unwrap();
        assert_eq!(saved["model"].as_str(), Some("demo"));
        assert_eq!(
            saved["mcp_servers"].get("vex").is_some(),
            action == "install"
        );
    }
}
