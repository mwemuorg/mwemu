use std::{fs, process};

use libmwemu::ApiMode;
use libmwemu::emu::object_handle::file_handle::{FileHandle, GENERIC_READ, OPEN_EXISTING};
use libmwemu::emu32;
use libmwemu::serialization::Serialization;
use tempfile::tempdir;

use crate::{cli, cli_api_mode, cli_loop_limit, execute};

#[test]
fn restored_session_can_read_the_image_selected_on_the_command_line() {
    let dir = tempdir().unwrap();
    let image = dir.path().join("input.bin");
    let script = dir.path().join("empty.mwemu");
    let dump = dir.path().join("state.dump");
    let image = image.to_str().unwrap();
    let script = script.to_str().unwrap();
    let dump = dump.to_str().unwrap();
    let code = [0x90, 0xc3]; // nop, ret
    fs::write(image, code).unwrap();
    fs::write(script, "").unwrap();
    Serialization::dump(&emu32(), dump).unwrap();

    let mut emu = emu32();
    emu.cfg.exe_name = "input.bin".to_owned();
    let args = cli().get_matches_from(["mwemu", "--dump", dump, "--script", script]);
    assert_eq!(
        execute(&mut emu, &args, image, None, None),
        process::ExitCode::SUCCESS
    );

    let mut file = FileHandle::new(
        &emu,
        r"C:\input.bin".to_owned(),
        GENERIC_READ,
        OPEN_EXISTING as u32,
        0,
        0,
    )
    .unwrap();
    let mut bytes = [0; 2];
    assert_eq!(file.read(&mut bytes).unwrap(), code.len());
    assert_eq!(bytes, code);
}

#[test]
fn winver_offline_requires_a_selected_windows_build() {
    assert!(
        cli()
            .get_matches_from_safe(["mwemu", "--winver-offline"])
            .is_err()
    );
    let matches = cli().get_matches_from(["mwemu", "--winver", "win11", "--winver-offline"]);
    assert!(matches.is_present("winver_offline"));
    assert_eq!(matches.value_of("winver"), Some("win11"));
}

#[test]
fn loop_limit_only_applies_with_noloops() {
    for (options, expected) in [
        (vec![], None),
        (vec!["--loop-limit", "2"], None),
        (vec!["--noloops"], Some(1_000_000)),
        (vec!["--noloops", "--loop-limit", "2"], Some(2)),
        (vec!["--noloops", "--loop-limit", "0"], Some(0)),
    ] {
        let matches = cli().get_matches_from(["mwemu"].into_iter().chain(options));
        assert_eq!(cli_loop_limit(&matches), expected);
    }
    assert!(
        cli()
            .get_matches_from_safe(["mwemu", "--loop-limit", "invalid"])
            .is_err()
    );
}

#[test]
fn api_policy_defaults() {
    let defaults = cli().get_matches_from(["mwemu"]);
    assert_eq!(cli_api_mode(&defaults), (None, false));

    let banzai = cli().get_matches_from(["mwemu", "--banzai"]);
    assert_eq!(
        cli_api_mode(&banzai),
        (Some(ApiMode::SimulateSuccess), true)
    );
}

#[test]
fn explicit_api_mode_overrides_banzai_without_warning() {
    for (option, mode) in [
        ("strict", ApiMode::Strict),
        ("simulate-fail", ApiMode::SimulateFail),
        ("simulate-success", ApiMode::SimulateSuccess),
    ] {
        for arguments in [
            vec!["mwemu", "--api-mode", option],
            vec!["mwemu", "--banzai", "--api-mode", option],
            vec!["mwemu", "--api-mode", option, "--banzai"],
        ] {
            let matches = cli().get_matches_from(arguments.clone());
            assert_eq!(cli_api_mode(&matches), (Some(mode), false), "{arguments:?}");
        }
    }
}

#[test]
fn strict_api_overrides_mode_and_banzai_without_warning() {
    for option in [
        None,
        Some("strict"),
        Some("simulate-fail"),
        Some("simulate-success"),
    ] {
        for banzai in [false, true] {
            let mut arguments = vec!["mwemu", "--strict-api"];
            if let Some(option) = option {
                arguments.extend(["--api-mode", option]);
            }
            if banzai {
                arguments.push("--banzai");
            }
            let matches = cli().get_matches_from(arguments.clone());
            assert_eq!(
                cli_api_mode(&matches),
                (Some(ApiMode::Strict), false),
                "{arguments:?}"
            );
        }
    }
}

#[test]
fn invalid_api_mode_is_rejected_even_with_banzai() {
    assert!(
        cli()
            .get_matches_from_safe(["mwemu", "--banzai", "--api-mode", "unknown"])
            .is_err()
    );
}
