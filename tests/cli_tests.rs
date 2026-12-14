use thermocap::cli::{is_smc_helper_invocation, run_smc_helper_mode};
use thermocap::runner::{is_numeric_cap, is_percent_spec};

#[test]
fn helper_mode_detection_matches_basename() {
    assert!(is_smc_helper_invocation(Some("thermocap-smc")));
    assert!(is_smc_helper_invocation(Some(
        "/Library/PrivilegedHelperTools/thermocap-smc"
    )));
    assert!(!is_smc_helper_invocation(Some("thcap")));
    assert!(!is_smc_helper_invocation(Some("/opt/homebrew/bin/thcap")));
}

#[test]
fn helper_mode_refuses_non_smc_subcommands() {
    for forbidden in ["run", "setup", "uninstall", "_watchdog", "off"] {
        let code = run_smc_helper_mode(&[forbidden.to_string()]);
        // Returns exit code 2 (Unknown command) or 1 (if AppleSMC unavailable in sandbox) — never executes!
        assert_ne!(code, 0, "helper mode must refuse '{forbidden}'");
    }
}

#[test]
fn cap_and_percent_parsers_validate_inputs() {
    assert!(is_numeric_cap("80"));
    assert!(is_numeric_cap("75.5"));
    assert!(is_numeric_cap("176"));
    assert!(!is_numeric_cap("80%"));
    assert!(!is_numeric_cap("8"));
    assert!(!is_numeric_cap("1000"));
    assert!(!is_numeric_cap("abc"));

    assert!(is_percent_spec("50%"));
    assert!(is_percent_spec("100%"));
    assert!(!is_percent_spec("80"));
    assert!(!is_percent_spec("%"));
}
