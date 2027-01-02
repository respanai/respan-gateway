use std::process::Command;

fn run_proxy_check(extra_args: &[&str], respan_config: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_respan-gateway"))
        .env("RESPAN_CONFIG", respan_config)
        .args(["proxy", "--anthropic", "--check"])
        .args(extra_args)
        .output()
        .unwrap_or_else(|e| panic!("failed to run respan-gateway: {e}"))
}

#[test]
fn proxy_ignores_nonexistent_respan_config_from_env() {
    let output = run_proxy_check(&[], "/nonexistent/gateway.toml");
    assert!(
        output.status.success(),
        "expected exit 0, got {:?}; stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn proxy_refuses_explicit_config_even_when_respan_config_is_set() {
    let output = run_proxy_check(
        &["--config", "/nonexistent/gateway.toml"],
        "/nonexistent/gateway.toml",
    );
    assert!(
        !output.status.success(),
        "expected non-zero exit when --config is passed explicitly"
    );
}
