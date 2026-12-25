use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use tempfile::tempdir;

#[test]
fn cli_collect_scenarios() {
    let bin_path = env!("CARGO_BIN_EXE_agy-usage");
    let script_dir = tempdir().unwrap();

    // 1. Successful agy returning fixture
    let fake_agy_ok = script_dir.path().join("fake_agy_ok.sh");
    let fixture_path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/usage.json");
    let script_content = format!("#!/bin/sh\ncat \"{}\"\n", fixture_path);
    fs::write(&fake_agy_ok, script_content).unwrap();
    fs::set_permissions(&fake_agy_ok, fs::Permissions::from_mode(0o755)).unwrap();

    let data_dir1 = tempdir().unwrap();
    let data_path1 = data_dir1.path();

    // Run 1: collect 4 buckets
    let status1 = Command::new(bin_path)
        .arg("--data-dir")
        .arg(data_path1)
        .arg("collect")
        .env("AGY_BIN", &fake_agy_ok)
        .status()
        .expect("failed to run agy-usage collect");
    assert!(status1.success());

    let samples_file = data_path1.join("samples.jsonl");
    assert!(samples_file.exists());
    let lines1: Vec<_> = fs::read_to_string(&samples_file)
        .unwrap()
        .lines()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(lines1.len(), 4);
    assert!(data_path1.join("dashboard.html").exists());

    // Run 2: second collect appends 4 more buckets
    let status2 = Command::new(bin_path)
        .arg("--data-dir")
        .arg(data_path1)
        .arg("collect")
        .env("AGY_BIN", &fake_agy_ok)
        .status()
        .expect("failed to run agy-usage collect");
    assert!(status2.success());
    let lines2: Vec<_> = fs::read_to_string(&samples_file)
        .unwrap()
        .lines()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(lines2.len(), 8);

    // 2. agy command exits with error code 1
    let fake_agy_fail = script_dir.path().join("fake_agy_fail.sh");
    fs::write(&fake_agy_fail, "#!/bin/sh\necho 'error' >&2\nexit 1\n").unwrap();
    fs::set_permissions(&fake_agy_fail, fs::Permissions::from_mode(0o755)).unwrap();

    let data_dir2 = tempdir().unwrap();
    let data_path2 = data_dir2.path();
    let status_fail = Command::new(bin_path)
        .arg("--data-dir")
        .arg(data_path2)
        .arg("collect")
        .env("AGY_BIN", &fake_agy_fail)
        .status()
        .expect("failed to run agy-usage collect");
    assert!(!status_fail.success());
    assert!(!data_path2.join("samples.jsonl").exists());

    // 3. agy outputs fixture with all buckets disabled / remaining_fraction removed
    let raw_fixture = include_str!("../tests/fixtures/usage.json");
    let mut fixture_val: serde_json::Value = serde_json::from_str(raw_fixture).unwrap();
    if let Some(groups) = fixture_val
        .pointer_mut("/command/data/groups")
        .and_then(|v| v.as_array_mut())
    {
        for g in groups {
            if let Some(buckets) = g.get_mut("buckets").and_then(|v| v.as_array_mut()) {
                for b in buckets {
                    if let Some(obj) = b.as_object_mut() {
                        obj.remove("remaining_fraction");
                    }
                }
            }
        }
    }
    let disabled_fixture = serde_json::to_string(&fixture_val).unwrap();
    let fake_agy_disabled = script_dir.path().join("fake_agy_disabled.sh");
    fs::write(
        &fake_agy_disabled,
        format!("#!/bin/sh\ncat << 'EOF'\n{}\nEOF\n", disabled_fixture),
    )
    .unwrap();
    fs::set_permissions(&fake_agy_disabled, fs::Permissions::from_mode(0o755)).unwrap();

    let data_dir3 = tempdir().unwrap();
    let data_path3 = data_dir3.path();
    let status_disabled = Command::new(bin_path)
        .arg("--data-dir")
        .arg(data_path3)
        .arg("collect")
        .env("AGY_BIN", &fake_agy_disabled)
        .status()
        .expect("failed to run agy-usage collect");
    assert!(!status_disabled.success());
    assert!(!data_path3.join("samples.jsonl").exists());
}

#[test]
fn cli_validations() {
    let bin_path = env!("CARGO_BIN_EXE_agy-usage");
    let dir = tempdir().unwrap();

    // 1. Negative history_days is rejected by clap (u32 parse failure)
    let status_neg = Command::new(bin_path)
        .arg("--history-days")
        .arg("-5")
        .arg("show")
        .arg("--once")
        .status()
        .expect("failed to run agy-usage");
    assert!(!status_neg.success());

    // 2. Out-of-range history_days (4294967295) is rejected by clap range parser
    let status_huge = Command::new(bin_path)
        .arg("--history-days")
        .arg("4294967295")
        .arg("show")
        .arg("--once")
        .status()
        .expect("failed to run agy-usage");
    assert!(!status_huge.success());

    // 3. Directory passed to AGY_BIN is rejected by resolve_agy_bin in install-timer
    let status_dir = Command::new(bin_path)
        .env("AGY_BIN", dir.path())
        .env("PATH", "")
        .arg("install-timer")
        .status()
        .expect("failed to run agy-usage");
    assert!(!status_dir.success());

    // 4. Non-executable regular file passed to AGY_BIN is rejected by resolve_agy_bin
    let non_exec_file = dir.path().join("fake_agy_nonexec");
    fs::write(&non_exec_file, "not executable").unwrap();
    fs::set_permissions(&non_exec_file, fs::Permissions::from_mode(0o644)).unwrap();
    let status_nonexec = Command::new(bin_path)
        .env("AGY_BIN", &non_exec_file)
        .env("PATH", "")
        .arg("install-timer")
        .status()
        .expect("failed to run agy-usage");
    assert!(!status_nonexec.success());

    // 5. Invalid AGY_BIN fails fast even if a valid executable 'agy' exists on PATH
    let valid_path_dir = dir.path().join("valid_bin");
    fs::create_dir_all(&valid_path_dir).unwrap();
    let valid_agy = valid_path_dir.join("agy");
    fs::write(&valid_agy, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&valid_agy, fs::Permissions::from_mode(0o755)).unwrap();

    let output_failfast = Command::new(bin_path)
        .env("AGY_BIN", &non_exec_file)
        .env("PATH", &valid_path_dir)
        .arg("install-timer")
        .output()
        .expect("failed to run agy-usage");
    assert!(!output_failfast.status.success());
    let stderr_failfast = String::from_utf8_lossy(&output_failfast.stderr);
    assert!(
        stderr_failfast.contains("AGY_BIN is set to"),
        "expected fail-fast error, got: {}",
        stderr_failfast
    );

    // 6. Empty PATH element does not pick up ./agy in working directory
    let run_dir = tempdir().unwrap();
    let local_agy = run_dir.path().join("agy");
    fs::write(&local_agy, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&local_agy, fs::Permissions::from_mode(0o755)).unwrap();

    let output_emptypath = Command::new(bin_path)
        .current_dir(run_dir.path())
        .env_remove("AGY_BIN")
        .env("PATH", ":::/nonexistent::")
        .arg("install-timer")
        .output()
        .expect("failed to run agy-usage");
    assert!(!output_emptypath.status.success());
    let stderr_emptypath = String::from_utf8_lossy(&output_emptypath.stderr);
    assert!(
        stderr_emptypath.contains("could not find executable 'agy' on PATH"),
        "expected PATH not found error, got: {}",
        stderr_emptypath
    );

    // 7. `collect` enforces the same absolute-PATH and $AGY_BIN validation as `install-timer`/`doctor`
    let sentinel = run_dir.path().join("executed_local_agy");
    fs::write(
        &local_agy,
        format!("#!/bin/sh\ntouch \"{}\"\necho '{{}}'\n", sentinel.display()),
    )
    .unwrap();
    fs::set_permissions(&local_agy, fs::Permissions::from_mode(0o755)).unwrap();

    let collect_rel_out = Command::new(bin_path)
        .current_dir(run_dir.path())
        .env_remove("AGY_BIN")
        .env("PATH", "::.:./bin:/nonexistent::")
        .args(["--data-dir", &dir.path().display().to_string(), "collect"])
        .output()
        .expect("failed to run agy-usage collect");
    assert!(!collect_rel_out.status.success());
    assert!(
        !sentinel.exists(),
        "collect must never execute ./agy from empty/relative PATH entries"
    );
    let stderr_collect_rel = String::from_utf8_lossy(&collect_rel_out.stderr);
    assert!(
        stderr_collect_rel.contains("could not find executable 'agy' on PATH"),
        "expected PATH error, got: {stderr_collect_rel}"
    );

    let collect_bad_env = Command::new(bin_path)
        .env("AGY_BIN", &non_exec_file)
        .env("PATH", &valid_path_dir)
        .args(["--data-dir", &dir.path().display().to_string(), "collect"])
        .output()
        .expect("failed to run agy-usage collect");
    assert!(!collect_bad_env.status.success());
    let stderr_collect_env = String::from_utf8_lossy(&collect_bad_env.stderr);
    assert!(
        stderr_collect_env.contains("AGY_BIN is set to"),
        "expected AGY_BIN error, got: {stderr_collect_env}"
    );
}

fn run_html(data: &std::path::Path, extra: &[&str]) -> std::process::Output {
    let out_file = data.join("out.html");
    let mut args: Vec<String> = vec!["--data-dir".into(), data.display().to_string()];
    args.extend(extra.iter().map(|s| s.to_string()));
    args.extend([
        "html".into(),
        "--out".into(),
        out_file.display().to_string(),
    ]);
    Command::new(env!("CARGO_BIN_EXE_agy-usage"))
        .args(&args)
        .output()
        .unwrap()
}

fn html_clock(out: &std::process::Output, data: &std::path::Path) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let html = std::fs::read_to_string(data.join("out.html")).unwrap();
    let start = html.find("\"clock\":\"").expect("clock missing") + "\"clock\":\"".len();
    html[start..start + 3].to_string()
}

#[test]
fn cli_clock_flag_overrides_detection() {
    let dir = tempdir().unwrap();
    let out = run_html(dir.path(), &["--clock", "12h"]);
    assert_eq!(html_clock(&out, dir.path()), "12h");
    let out = run_html(dir.path(), &["--clock", "24h"]);
    assert_eq!(html_clock(&out, dir.path()), "24h");
}

#[test]
fn cli_clock_flag_rejects_unknown_value() {
    let dir = tempdir().unwrap();
    let out = run_html(dir.path(), &["--clock", "13h"]);
    assert!(!out.status.success());
}

fn run_html_with_path(data: &std::path::Path, path_env: &std::path::Path) -> String {
    let out_file = data.join("out.html");
    let out = Command::new(env!("CARGO_BIN_EXE_agy-usage"))
        .args(["--data-dir", &data.display().to_string()])
        .args(["html", "--out", &out_file.display().to_string()])
        .env("PATH", path_env)
        .env_remove("XDG_CURRENT_DESKTOP")
        .output()
        .unwrap();
    html_clock(&out, data)
}

/// Fake probe that only answers when invoked with exactly `expected_args`.
fn fake_probe(dir: &std::path::Path, name: &str, expected_args: &str, output: &str) {
    let p = dir.join(name);
    let script = format!(
        "#!/bin/sh\n[ \"$*\" = \"{expected_args}\" ] || exit 1\nprintf '%s\\n' \"{output}\"\n"
    );
    fs::write(&p, script).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn cli_clock_auto_falls_back_to_24h_without_probes() {
    let dir = tempdir().unwrap();
    // Neither gsettings nor locale can be found.
    let empty_bin = tempdir().unwrap();
    assert_eq!(run_html_with_path(dir.path(), empty_bin.path()), "24h");
}

#[cfg(not(target_os = "macos"))]
#[test]
fn cli_clock_auto_prefers_desktop_setting_over_locale() {
    let dir = tempdir().unwrap();
    let bin = tempdir().unwrap();
    fake_probe(
        bin.path(),
        "gsettings",
        "get org.gnome.desktop.interface clock-format",
        "'12h'",
    );
    fake_probe(bin.path(), "locale", "t_fmt", "%T");
    assert_eq!(run_html_with_path(dir.path(), bin.path()), "12h");
}

#[cfg(not(target_os = "macos"))]
#[test]
fn cli_clock_auto_gates_gsettings_by_desktop_env() {
    let dir = tempdir().unwrap();
    let bin = tempdir().unwrap();
    fake_probe(
        bin.path(),
        "gsettings",
        "get org.gnome.desktop.interface clock-format",
        "'12h'",
    );
    fake_probe(bin.path(), "locale", "t_fmt", "%T");

    let run_with_de = |de: &str| {
        let out_file = dir.path().join("out.html");
        let out = Command::new(env!("CARGO_BIN_EXE_agy-usage"))
            .args(["--data-dir", &dir.path().display().to_string()])
            .args(["html", "--out", &out_file.display().to_string()])
            .env("PATH", bin.path())
            .env("XDG_CURRENT_DESKTOP", de)
            .output()
            .unwrap();
        html_clock(&out, dir.path())
    };

    assert_eq!(run_with_de("GNOME"), "12h");
    assert_eq!(run_with_de("KDE"), "24h");
}

#[test]
fn cli_clock_auto_uses_locale_without_desktop_setting() {
    let dir = tempdir().unwrap();
    let bin = tempdir().unwrap();
    fake_probe(bin.path(), "locale", "t_fmt", "%r");
    assert_eq!(run_html_with_path(dir.path(), bin.path()), "12h");
}

#[test]
fn cli_rejects_retention_days_below_minimum() {
    let dir = tempdir().unwrap();
    let out = run_html(dir.path(), &["--retention-days", "7"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("8..=36500"), "unexpected stderr: {stderr}");
}

#[test]
fn cli_rejects_explicit_retention_less_than_history() {
    let dir = tempdir().unwrap();
    let out = run_html(
        dir.path(),
        &["--history-days", "60", "--retention-days", "30"],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(
        stderr.contains("cannot be less than --history-days"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn cli_accepts_explicit_retention_equal_to_history() {
    let dir = tempdir().unwrap();
    let out = run_html(
        dir.path(),
        &["--history-days", "30", "--retention-days", "30"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Regression guard: units installed before Phase 3 pass --history-days without
/// --retention-days. These must keep working even when history > 90.
#[test]
fn cli_accepts_large_history_without_retention_flag() {
    let dir = tempdir().unwrap();
    let out = run_html(dir.path(), &["--history-days", "120"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn cli_lazy_pruning_on_collect() {
    let bin_path = env!("CARGO_BIN_EXE_agy-usage");
    let script_dir = tempdir().unwrap();
    let fake_agy_ok = script_dir.path().join("fake_agy_ok.sh");
    let fixture_path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/usage.json");
    fs::write(
        &fake_agy_ok,
        format!("#!/bin/sh\ncat \"{}\"\n", fixture_path),
    )
    .unwrap();
    fs::set_permissions(&fake_agy_ok, fs::Permissions::from_mode(0o755)).unwrap();

    let data_dir = tempdir().unwrap();
    let samples_file = data_dir.path().join("samples.jsonl");

    // Seed with a sample 200 days old
    let old_ts = chrono::Utc::now() - chrono::Duration::days(200);
    let old_sample = agy_usage::model::Sample {
        ts: old_ts,
        group: "Old Group".to_string(),
        bucket_id: "old_bucket".to_string(),
        window: "5h".to_string(),
        remaining: 0.5,
        reset_time: Some(old_ts + chrono::Duration::hours(5)),
        disabled: false,
    };
    agy_usage::store::append(&samples_file, std::slice::from_ref(&old_sample)).unwrap();

    // Run collect with --retention-days 90
    let status = Command::new(bin_path)
        .arg("--data-dir")
        .arg(data_dir.path())
        .arg("--retention-days")
        .arg("90")
        .arg("collect")
        .arg("--no-html")
        .env("AGY_BIN", &fake_agy_ok)
        .status()
        .expect("failed to run agy-usage collect");
    assert!(status.success());

    let loaded = agy_usage::store::load(&samples_file).unwrap();
    assert_eq!(loaded.samples.len(), 4);
    assert!(!loaded.samples.iter().any(|s| s.bucket_id == "old_bucket"));
}

fn is_yyyy_mm_dd(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 10
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
}

fn latest_changelog_release_date<'a>(ver: &str, changelog: &'a str) -> Result<&'a str, String> {
    let expected_header = format!("## [{ver}] - ");
    let latest_release_line = changelog
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("## [") && *line != "## [Unreleased]");
    match latest_release_line {
        Some(line) if line.starts_with(&expected_header) => {
            let date_part = &line[expected_header.len()..];
            if !is_yyyy_mm_dd(date_part) {
                return Err(format!(
                    "CHANGELOG.md release header '{line}' does not have a valid YYYY-MM-DD date"
                ));
            }
            Ok(date_part)
        }
        _ => Err(format!(
            "CHANGELOG.md is missing release section header '{expected_header}<YYYY-MM-DD>' as latest release"
        )),
    }
}

fn read_png_software_stamps(png_bytes: &[u8], label: &str) -> Result<Vec<String>, String> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if !png_bytes.starts_with(PNG_SIG) {
        return Err(format!("{label} is not a valid PNG"));
    }

    let mut pos = PNG_SIG.len();
    let mut stamps = Vec::new();
    let mut saw_iend = false;

    while pos < png_bytes.len() {
        if pos + 12 > png_bytes.len() {
            return Err(format!(
                "{label} has a truncated PNG chunk header at offset {pos}"
            ));
        }
        let len = u32::from_be_bytes(png_bytes[pos..pos + 4].try_into().unwrap()) as usize;
        let chunk_type = &png_bytes[pos + 4..pos + 8];
        let Some(chunk_end) = pos.checked_add(12).and_then(|n| n.checked_add(len)) else {
            return Err(format!("{label} has a PNG chunk length overflow at {pos}"));
        };
        if chunk_end > png_bytes.len() {
            return Err(format!("{label} has a truncated PNG chunk at offset {pos}"));
        }
        let data = &png_bytes[pos + 8..pos + 8 + len];

        if chunk_type == b"tEXt" && data.starts_with(b"Software\0") {
            let val = std::str::from_utf8(&data["Software\0".len()..])
                .map_err(|_| format!("{label} has invalid UTF-8 in PNG Software chunk"))?;
            stamps.push(val.to_string());
        }

        if chunk_type == b"IEND" {
            if len != 0 || chunk_end != png_bytes.len() {
                return Err(format!("{label} has a malformed PNG IEND chunk"));
            }
            saw_iend = true;
            break;
        }

        pos = chunk_end;
    }

    if !saw_iend {
        return Err(format!("{label} is missing PNG IEND chunk"));
    }

    Ok(stamps)
}

fn verify_screenshot_stamps(
    ver: &str,
    changelog: &str,
    screenshots: &[(&str, &[u8])],
) -> Result<(), String> {
    let release_date = latest_changelog_release_date(ver, changelog)?;
    let expected_stamp = format!("agy-usage v{ver} ({release_date})");

    for &(label, png_bytes) in screenshots {
        let stamps = read_png_software_stamps(png_bytes, label)?;
        if stamps.is_empty() {
            return Err(format!(
                "{label} is missing PNG Software metadata stamp (expected `{expected_stamp}`); run `cargo run --example generate_screenshots`"
            ));
        }
        if stamps.as_slice() != [expected_stamp.as_str()] {
            return Err(format!(
                "{label} PNG Software stamp `{}` is out of sync with v{ver} ({release_date}); run `cargo run --example generate_screenshots`",
                stamps.join(", ")
            ));
        }
    }

    Ok(())
}

fn verify_release_sync(
    ver: &str,
    readme: &str,
    changelog: &str,
    cargo_lock: &str,
) -> Result<(), String> {
    let expected_url = format!(
        "https://github.com/danieljov/agy-usage/releases/download/v{ver}/agy-usage-v{ver}-x86_64-unknown-linux-gnu.tar.gz"
    );
    if !readme.contains(&expected_url) {
        return Err(format!(
            "README.md is missing expected release tarball URL for v{ver}: {expected_url}"
        ));
    }

    // Ensure no stale release download URLs or tarball filenames remain in README.md
    for (idx, _) in readme.match_indices("releases/download/v") {
        let after = &readme[idx + "releases/download/v".len()..];
        let found_ver = after.split('/').next().unwrap_or("");
        if found_ver != ver {
            return Err(format!(
                "README.md contains stale release version v{found_ver} (expected v{ver})"
            ));
        }
    }
    for (idx, _) in readme.match_indices("agy-usage-v") {
        let after = &readme[idx + "agy-usage-v".len()..];
        let arch_pos = ["-x86_64-", "-aarch64-"]
            .into_iter()
            .filter_map(|arch| after.find(arch))
            .min();
        let found_ver = match arch_pos {
            Some(pos) => &after[..pos],
            None => after.split_whitespace().next().unwrap_or(""),
        };
        if found_ver != ver {
            return Err(format!(
                "README.md contains stale tarball version v{found_ver} (expected v{ver})"
            ));
        }
    }

    latest_changelog_release_date(ver, changelog)?;

    let expected_link_prefix = format!("[{ver}]: https://github.com/danieljov/agy-usage/");
    let has_matching_link = changelog.lines().map(str::trim).any(|line| {
        line.starts_with(&expected_link_prefix)
            && (line.ends_with(&format!("...v{ver}")) || line.ends_with(&format!("/v{ver}")))
    });
    if !has_matching_link {
        return Err(format!(
            "CHANGELOG.md is missing comparison/release link for [{ver}] ending with v{ver}"
        ));
    }

    let expected_version_line = format!("version = \"{ver}\"");
    let has_lock_entry = cargo_lock
        .lines()
        .zip(cargo_lock.lines().skip(1))
        .any(|(l1, l2)| l1.trim() == "name = \"agy-usage\"" && l2.trim() == expected_version_line);
    if !has_lock_entry {
        return Err(format!(
            "Cargo.lock version for agy-usage does not match Cargo.toml version {ver}"
        ));
    }

    Ok(())
}

fn verify_msrv_and_security_policy(
    msrv: &str,
    readme: &str,
    security_md: &str,
) -> Result<(), String> {
    if msrv.is_empty() {
        return Err("Cargo.toml is missing rust-version (MSRV) field".to_string());
    }

    let expected_msrv_line = format!("Ensure Rust {msrv}+ is installed:");
    if !readme
        .lines()
        .map(str::trim)
        .any(|line| line == expected_msrv_line)
    {
        return Err(format!(
            "README.md is missing expected MSRV line '{expected_msrv_line}' matching Cargo.toml rust-version = \"{msrv}\""
        ));
    }

    for (idx, _) in readme.match_indices("Ensure Rust ") {
        let after = &readme[idx + "Ensure Rust ".len()..];
        let line = after.lines().next().unwrap_or("").trim();
        let found_msrv = line.strip_suffix("+ is installed:").unwrap_or(line);
        if found_msrv != msrv {
            return Err(format!(
                "README.md contains stale Rust version requirement '{found_msrv}' (expected '{msrv}')"
            ));
        }
    }

    let has_supported_versions = security_md
        .lines()
        .map(str::trim)
        .any(|line| line == "## Supported Versions");
    let has_reporting_section = security_md
        .lines()
        .map(str::trim)
        .any(|line| line == "## Reporting a Vulnerability");
    if !has_supported_versions || !has_reporting_section {
        return Err(
            "SECURITY.md is missing required 'Supported Versions' or 'Reporting a Vulnerability' sections"
                .to_string(),
        );
    }

    let advisory_url = "https://github.com/danieljov/agy-usage/security/advisories/new";
    if !security_md.contains(advisory_url) {
        return Err(format!(
            "SECURITY.md is missing GitHub Private Vulnerability Reporting URL: {advisory_url}"
        ));
    }

    Ok(())
}

#[test]
fn release_metadata_and_docs_stay_in_sync() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let ver = env!("CARGO_PKG_VERSION");
    let msrv = env!("CARGO_PKG_RUST_VERSION");
    let readme = fs::read_to_string(format!("{manifest_dir}/README.md")).unwrap();
    let changelog = fs::read_to_string(format!("{manifest_dir}/CHANGELOG.md")).unwrap();
    let cargo_lock = fs::read_to_string(format!("{manifest_dir}/Cargo.lock")).unwrap();
    let security_md = fs::read_to_string(format!("{manifest_dir}/SECURITY.md")).unwrap();

    if let Err(err) = verify_release_sync(ver, &readme, &changelog, &cargo_lock) {
        panic!("Release metadata out of sync with Cargo.toml (v{ver}): {err}");
    }
    if let Err(err) = verify_msrv_and_security_policy(msrv, &readme, &security_md) {
        panic!("MSRV or SECURITY.md out of sync with Cargo.toml (rust-version {msrv}): {err}");
    }

    let dash_path = Path::new(manifest_dir).join("assets/screenshots/dashboard.png");
    let tui_path = Path::new(manifest_dir).join("assets/screenshots/tui.png");
    let git_dir = Path::new(manifest_dir).join(".git");
    if git_dir.exists() || dash_path.exists() || tui_path.exists() {
        let dashboard_png = fs::read(&dash_path).unwrap_or_else(|e| {
            panic!(
                "Missing {}: {e}; run `cargo run --example generate_screenshots`",
                dash_path.display()
            )
        });
        let tui_png = fs::read(&tui_path).unwrap_or_else(|e| {
            panic!(
                "Missing {}: {e}; run `cargo run --example generate_screenshots`",
                tui_path.display()
            )
        });
        if let Err(err) = verify_screenshot_stamps(
            ver,
            &changelog,
            &[
                ("assets/screenshots/dashboard.png", &dashboard_png),
                ("assets/screenshots/tui.png", &tui_png),
            ],
        ) {
            panic!("Release screenshots out of sync with Cargo.toml (v{ver}): {err}");
        }
    }

    // Negative boundary assertions: any forgotten file on a version bump must fail
    let next_ver = "9.9.9";
    assert!(
        verify_release_sync(next_ver, &readme, &changelog, &cargo_lock)
            .unwrap_err()
            .contains("README.md is missing expected release tarball URL")
    );

    let updated_readme = readme.replace(&format!("v{ver}"), &format!("v{next_ver}"));
    assert!(
        verify_release_sync(next_ver, &updated_readme, &changelog, &cargo_lock)
            .unwrap_err()
            .contains("CHANGELOG.md is missing release section header")
    );

    let stale_readme = format!(
        "{updated_readme}\nhttps://github.com/danieljov/agy-usage/releases/download/v0.1.0/agy-usage-v0.1.0-x86_64-unknown-linux-gnu.tar.gz"
    );
    assert!(
        verify_release_sync(next_ver, &stale_readme, &changelog, &cargo_lock)
            .unwrap_err()
            .contains("README.md contains stale release version v0.1.0")
    );

    let updated_changelog_no_link = changelog.replace(
        "## [Unreleased]",
        &format!("## [Unreleased]\n\n## [{next_ver}] - 2026-10-22"),
    );
    assert!(
        verify_release_sync(
            next_ver,
            &updated_readme,
            &updated_changelog_no_link,
            &cargo_lock
        )
        .unwrap_err()
        .contains("CHANGELOG.md is missing comparison/release link")
    );

    let updated_changelog_full = format!(
        "{updated_changelog_no_link}\n[{next_ver}]: https://github.com/danieljov/agy-usage/compare/v{ver}...v{next_ver}\n"
    );
    assert!(
        verify_release_sync(
            next_ver,
            &updated_readme,
            &updated_changelog_full,
            &cargo_lock
        )
        .unwrap_err()
        .contains("Cargo.lock version for agy-usage does not match")
    );

    let updated_lock = cargo_lock.replace(
        &format!("name = \"agy-usage\"\nversion = \"{ver}\""),
        &format!("name = \"agy-usage\"\nversion = \"{next_ver}\""),
    );
    assert!(
        verify_release_sync(
            next_ver,
            &updated_readme,
            &updated_changelog_full,
            &updated_lock
        )
        .is_ok()
    );

    // CRLF line endings in Cargo.lock are handled cleanly
    let crlf_lock = updated_lock.replace('\n', "\r\n");
    assert!(
        verify_release_sync(
            next_ver,
            &updated_readme,
            &updated_changelog_full,
            &crlf_lock
        )
        .is_ok()
    );

    // Hyphenated prerelease versions (e.g. 9.9.9-rc.1) and aarch64 tarball names are parsed accurately
    let pre_ver = "9.9.9-rc.1";
    let pre_readme = format!(
        "{}\nhttps://github.com/danieljov/agy-usage/releases/download/v{pre_ver}/agy-usage-v{pre_ver}-aarch64-apple-darwin.tar.gz",
        readme.replace(&format!("v{ver}"), &format!("v{pre_ver}"))
    );
    let pre_changelog = format!(
        "{}\n[{pre_ver}]: https://github.com/danieljov/agy-usage/compare/v{ver}...v{pre_ver}\n",
        changelog.replace(
            "## [Unreleased]",
            &format!("## [Unreleased]\n\n## [{pre_ver}] - 2026-10-22")
        )
    );
    let pre_lock = cargo_lock.replace(
        &format!("name = \"agy-usage\"\nversion = \"{ver}\""),
        &format!("name = \"agy-usage\"\nversion = \"{pre_ver}\""),
    );
    assert!(verify_release_sync(pre_ver, &pre_readme, &pre_changelog, &pre_lock).is_ok());

    // Asymmetric desync: CHANGELOG.md bumped to 9.9.9 while Cargo.toml is still at current `ver`
    assert!(
        verify_release_sync(ver, &readme, &updated_changelog_full, &cargo_lock)
            .unwrap_err()
            .contains("CHANGELOG.md is missing release section header")
    );

    // Screenshot stamp negative and positive boundary assertions
    let fake_stamped_png = |stamp_ver: &str, stamp_date: &str| -> Vec<u8> {
        let payload = format!("Software\0agy-usage v{stamp_ver} ({stamp_date})");
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(b"tEXt");
        out.extend_from_slice(payload.as_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(b"\x00\x00\x00\x00IEND\xae\x42\x60\x82");
        out
    };

    let stale_ver_png = fake_stamped_png(ver, "2026-10-25");
    let fresh_png = fake_stamped_png(next_ver, "2026-10-22");
    let wrong_date_png = fake_stamped_png(next_ver, "2026-10-14");
    let unstamped_png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x00IEND\xae\x42\x60\x82".to_vec();

    // 1. Stale dashboard.png fails when version bumps to 9.9.9
    assert!(
        verify_screenshot_stamps(
            next_ver,
            &updated_changelog_full,
            &[
                ("assets/screenshots/dashboard.png", &stale_ver_png),
                ("assets/screenshots/tui.png", &fresh_png),
            ],
        )
        .unwrap_err()
        .contains("assets/screenshots/dashboard.png PNG Software stamp")
    );

    // 2. Updated dashboard.png + stale tui.png fails on tui.png
    assert!(
        verify_screenshot_stamps(
            next_ver,
            &updated_changelog_full,
            &[
                ("assets/screenshots/dashboard.png", &fresh_png),
                ("assets/screenshots/tui.png", &stale_ver_png),
            ],
        )
        .unwrap_err()
        .contains("assets/screenshots/tui.png PNG Software stamp")
    );

    // 3. Matching version (9.9.9) but mismatched release date fails
    assert!(
        verify_screenshot_stamps(
            next_ver,
            &updated_changelog_full,
            &[
                ("assets/screenshots/dashboard.png", &fresh_png),
                ("assets/screenshots/tui.png", &wrong_date_png),
            ],
        )
        .unwrap_err()
        .contains("is out of sync with v9.9.9 (2026-10-22)")
    );

    // 4. Valid PNG without a Software tEXt chunk fails
    assert!(
        verify_screenshot_stamps(
            next_ver,
            &updated_changelog_full,
            &[
                ("assets/screenshots/dashboard.png", &unstamped_png),
                ("assets/screenshots/tui.png", &fresh_png),
            ],
        )
        .unwrap_err()
        .contains("is missing PNG Software metadata stamp")
    );

    // 5. Non-PNG bytes fail
    assert!(
        verify_screenshot_stamps(
            next_ver,
            &updated_changelog_full,
            &[
                ("assets/screenshots/dashboard.png", b"not a png"),
                ("assets/screenshots/tui.png", &fresh_png),
            ],
        )
        .unwrap_err()
        .contains("is not a valid PNG")
    );

    // 6. Both PNGs stamped with 9.9.9 (2026-10-22) pass
    assert!(
        verify_screenshot_stamps(
            next_ver,
            &updated_changelog_full,
            &[
                ("assets/screenshots/dashboard.png", &fresh_png),
                ("assets/screenshots/tui.png", &fresh_png),
            ],
        )
        .is_ok()
    );

    // MSRV and SECURITY.md negative boundary assertions
    assert!(
        verify_msrv_and_security_policy("", &readme, &security_md)
            .unwrap_err()
            .contains("Cargo.toml is missing rust-version")
    );
    assert!(
        verify_msrv_and_security_policy("1.99", &readme, &security_md)
            .unwrap_err()
            .contains("README.md is missing expected MSRV line")
    );
    let stale_msrv_readme = format!("{readme}\nEnsure Rust 1.99+ is installed:\n");
    assert!(
        verify_msrv_and_security_policy(msrv, &stale_msrv_readme, &security_md)
            .unwrap_err()
            .contains("README.md contains stale Rust version requirement '1.99'")
    );
    let malformed_preceding_msrv_readme = format!("Ensure Rust 1.85 is installed:\n{readme}");
    assert!(
        verify_msrv_and_security_policy(msrv, &malformed_preceding_msrv_readme, &security_md)
            .unwrap_err()
            .contains("README.md contains stale Rust version requirement '1.85 is installed:'")
    );
    assert!(
        verify_msrv_and_security_policy(msrv, &readme, "# Security Policy\n")
            .unwrap_err()
            .contains("SECURITY.md is missing required")
    );
    let security_without_url =
        "## Supported Versions\n\n## Reporting a Vulnerability\nEmail example@example.com\n";
    assert!(
        verify_msrv_and_security_policy(msrv, &readme, security_without_url)
            .unwrap_err()
            .contains("SECURITY.md is missing GitHub Private Vulnerability Reporting URL")
    );
}

#[test]
fn cli_version_flags() {
    let bin_path = env!("CARGO_BIN_EXE_agy-usage");
    let expected = format!("agy-usage {}\n", env!("CARGO_PKG_VERSION"));

    for flag in ["--version", "-V"] {
        let out = Command::new(bin_path)
            .arg(flag)
            .env_remove("HOME")
            .env_remove("XDG_DATA_HOME")
            .output()
            .expect("failed to execute agy-usage with version flag");
        assert!(
            out.status.success(),
            "expected {flag} to succeed, stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected);
        assert!(
            out.stderr.is_empty(),
            "expected empty stderr for {flag}, got: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn cli_completions_subcommand() {
    use std::io::Read;
    use std::process::Stdio;

    let bin_path = env!("CARGO_BIN_EXE_agy-usage");

    for shell in ["bash", "zsh", "fish", "elvish", "powershell"] {
        let out = Command::new(bin_path)
            .args(["completions", shell])
            .env_remove("HOME")
            .env_remove("XDG_DATA_HOME")
            .output()
            .expect("failed to execute agy-usage completions");
        assert!(
            out.status.success(),
            "expected completions {shell} to succeed, stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stderr.is_empty(),
            "expected empty stderr for completions {shell}, got: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(!stdout.trim().is_empty(), "empty output for {shell}");
        for expected_token in [
            "agy-usage",
            "collect",
            "show",
            "status",
            "doctor",
            "html",
            "install-timer",
            "interval",
            "uninstall-timer",
            "completions",
            "data-dir",
            "clock",
        ] {
            assert!(
                stdout.contains(expected_token),
                "completions {shell} output missing '{expected_token}'"
            );
        }
        if shell == "zsh" {
            // Verify DirPath hint on --data-dir produces zsh directory completion (`_files -/`)
            assert!(
                stdout.contains("_files -/"),
                "expected zsh completion to include directory hint `_files -/` for --data-dir"
            );
        }
    }

    // Negative boundary 1: unknown shell is rejected with non-zero exit status
    let bad_shell = Command::new(bin_path)
        .args(["completions", "tcsh"])
        .env_remove("HOME")
        .env_remove("XDG_DATA_HOME")
        .output()
        .expect("failed to execute agy-usage completions tcsh");
    assert!(!bad_shell.status.success());
    let bad_stderr = String::from_utf8_lossy(&bad_shell.stderr);
    assert!(
        bad_stderr.contains("invalid value 'tcsh'"),
        "unexpected stderr for invalid shell: {bad_stderr}"
    );
    assert!(bad_shell.stdout.is_empty());

    // Negative boundary 2: missing shell argument is rejected
    let missing_arg = Command::new(bin_path)
        .arg("completions")
        .env_remove("HOME")
        .env_remove("XDG_DATA_HOME")
        .output()
        .expect("failed to execute agy-usage completions without shell");
    assert!(!missing_arg.status.success());
    assert!(missing_arg.stdout.is_empty());

    // Negative boundary 3: invalid global --retention-days < --history-days is still rejected
    let bad_global = Command::new(bin_path)
        .args([
            "--history-days",
            "60",
            "--retention-days",
            "30",
            "completions",
            "bash",
        ])
        .env_remove("HOME")
        .env_remove("XDG_DATA_HOME")
        .output()
        .expect("failed to execute agy-usage with invalid retention-days");
    assert!(!bad_global.status.success());
    assert!(bad_global.stdout.is_empty());

    // BrokenPipe resilience: closing stdout pipe after 1 byte must exit 0 without panic
    let mut child = Command::new(bin_path)
        .args(["completions", "zsh"])
        .env_remove("HOME")
        .env_remove("XDG_DATA_HOME")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn agy-usage completions zsh");
    {
        let mut stdout = child.stdout.take().unwrap();
        let mut one_byte = [0u8; 1];
        stdout.read_exact(&mut one_byte).unwrap();
        // `stdout` drops here, closing the read end of the pipe
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "expected clean exit on broken pipe, got status {:?}, stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "expected empty stderr on broken pipe, got: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // Verify README.md documents the completions subcommand and Shell Completions setup
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let readme = fs::read_to_string(format!("{manifest_dir}/README.md")).unwrap();
    assert!(
        readme.contains("completions      Generate shell completion scripts"),
        "README.md CLI Reference is missing 'completions' entry"
    );
    assert!(
        readme.contains("### Shell Completions"),
        "README.md is missing '### Shell Completions' section"
    );
}

#[test]
fn release_workflow_configures_idempotent_crates_io_publish() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let workflow =
        fs::read_to_string(format!("{manifest_dir}/.github/workflows/release.yml")).unwrap();
    let ci_workflow =
        fs::read_to_string(format!("{manifest_dir}/.github/workflows/ci.yml")).unwrap();
    let install_sh = fs::read_to_string(format!("{manifest_dir}/install.sh")).unwrap();
    let readme = fs::read_to_string(format!("{manifest_dir}/README.md")).unwrap();

    // CI workflow enforces MSRV matching Cargo.toml rust-version
    let msrv = env!("CARGO_PKG_RUST_VERSION");
    assert!(
        ci_workflow.contains(&format!("dtolnay/rust-toolchain@{msrv}")),
        "ci.yml is missing MSRV job using dtolnay/rust-toolchain@{msrv}"
    );

    // Release workflow builds all 4 target triples
    for target in [
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
        "x86_64-apple-darwin",
        "aarch64-apple-darwin",
    ] {
        assert!(
            workflow.contains(target),
            "release.yml is missing target triple {target}"
        );
    }

    // install.sh supports Linux & Darwin on x86_64 & aarch64/arm64
    assert!(install_sh.contains("unknown-linux-gnu"));
    assert!(install_sh.contains("apple-darwin"));
    assert!(install_sh.contains("aarch64|arm64"));
    assert!(!install_sh.contains("Pre-compiled binaries are currently only built for Linux"));
    assert!(!install_sh.contains("Pre-compiled binaries for ${ARCH} are not yet available"));

    // OIDC Trusted Publishing permission alongside contents: write
    assert!(workflow.contains("contents: write"));
    assert!(workflow.contains("id-token: write"));

    // Verify step ordering: tag check -> lints -> tests -> GitHub release -> tarball cleanup -> cargo publish
    let idx_tag_check = workflow
        .find("Verify tag matches Cargo.toml")
        .expect("missing tag check step");
    let idx_lints = workflow
        .find("Check formatting and lints")
        .expect("missing lints step");
    let idx_tests = workflow
        .find("Run test suite")
        .expect("missing test suite step");
    let idx_gh_release = workflow
        .find("Upload to GitHub Release")
        .expect("missing GitHub Release step");
    let idx_cleanup = workflow
        .find("rm -rf agy-usage-")
        .expect("missing tarball cleanup before cargo publish");
    let idx_publish = workflow
        .find("cargo publish --locked")
        .expect("missing cargo publish --locked command");

    assert!(idx_tag_check < idx_lints);
    assert!(idx_lints < idx_tests);
    assert!(idx_tests < idx_gh_release);
    assert!(idx_gh_release < idx_cleanup);
    assert!(idx_cleanup < idx_publish);

    // Sparse index check and already-uploaded fallback for idempotency
    assert!(workflow.contains("https://index.crates.io/ag/y-/agy-usage"));
    assert!(workflow.contains("already uploaded|already exists"));
    assert!(workflow.contains("CARGO_REGISTRY_TOKEN"));
    assert!(workflow.contains("rust-lang/crates-io-auth-action@v1"));
    assert!(workflow.contains("steps.crates-check.outputs.has_token != 'true'"));
    assert!(workflow.contains("PKG_VER: ${{ steps.crates-check.outputs.pkg_ver }}"));
    assert!(!workflow.contains("PKG_VER=\"${{"));

    // README documents --version, TUI range keybinding, and crates.io release setup
    assert!(readme.contains("-V, --version"));
    assert!(readme.contains("`t`") || readme.contains("`w`"));
    assert!(readme.contains("CARGO_REGISTRY_TOKEN"));
    assert!(readme.contains("Trusted Publishing"));
}

#[test]
fn cli_html_and_show_once_load_only_the_history_window() {
    let data_dir = tempdir().unwrap();
    let samples_file = data_dir.path().join("samples.jsonl");
    let now = chrono::Utc::now();
    let mk = |ts: chrono::DateTime<chrono::Utc>, bucket_id: &str, remaining: f64| {
        agy_usage::model::Sample {
            ts,
            group: "Gemini Models".to_string(),
            bucket_id: bucket_id.to_string(),
            window: "5h".to_string(),
            remaining,
            reset_time: Some(ts + chrono::Duration::hours(3)),
            disabled: false,
        }
    };
    // Stale bucket last seen 60 days ago (beyond --history-days 30 + margin), and a
    // corrupt line among the old records that must not be reported.
    let stale = agy_usage::model::Sample {
        group: "Retired Models".to_string(),
        ..mk(now - chrono::Duration::days(60), "stale-bucket-5h", 0.4)
    };
    let recent = [
        mk(now - chrono::Duration::minutes(10), "live-bucket-5h", 0.9),
        mk(now - chrono::Duration::minutes(5), "live-bucket-5h", 0.8),
    ];
    // A retired bucket with an unknown window is stale too: it neither forces a
    // full-history load nor gets reported.
    let stale_monthly = agy_usage::model::Sample {
        group: "Retired Models".to_string(),
        window: "monthly".to_string(),
        ..mk(now - chrono::Duration::days(50), "stale-monthly", 0.7)
    };
    agy_usage::store::append(&samples_file, &[stale.clone(), stale_monthly]).unwrap();
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(&samples_file)
            .unwrap();
        f.write_all(b"{\"ts\":\"2000-01-01T00:00:00Z\",\"group\":\"truncated\n")
            .unwrap();
    }
    agy_usage::store::append(&samples_file, &recent).unwrap();

    let out = run_html(data_dir.path(), &["--clock", "24h", "--history-days", "30"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let html = fs::read_to_string(data_dir.path().join("out.html")).unwrap();
    assert!(html.contains("\"bucket_id\":\"live-bucket-5h\""));
    assert!(!html.contains("stale-bucket-5h"));
    assert!(!html.contains("stale-monthly"));
    assert!(!html.contains("Retired Models"));
    // The truncated line is not valid JSON, so even the timestamp-only parse fails
    // and it is reported once.
    assert!(String::from_utf8_lossy(&out.stderr).contains("skipped 1 corrupt lines"));

    // A long enough --history-days brings the stale bucket back.
    let out = run_html(data_dir.path(), &["--clock", "24h", "--history-days", "90"]);
    assert!(out.status.success());
    let html = fs::read_to_string(data_dir.path().join("out.html")).unwrap();
    assert!(html.contains("\"bucket_id\":\"stale-bucket-5h\""));
    assert!(html.contains("\"bucket_id\":\"live-bucket-5h\""));

    let out = Command::new(env!("CARGO_BIN_EXE_agy-usage"))
        .arg("--data-dir")
        .arg(data_dir.path())
        .args(["--clock", "24h", "show", "--once"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    // The table shows groups, not bucket ids.
    assert!(stdout.contains("Gemini Models"), "{stdout}");
    assert!(!stdout.contains("Retired Models"), "{stdout}");

    // The raw file is untouched by bounded loading.
    let loaded = agy_usage::store::load(&samples_file).unwrap();
    assert_eq!(loaded.samples.len(), 4);
    assert_eq!(loaded.skipped, 1);
}

#[test]
fn cli_html_uses_full_history_for_unknown_window_buckets() {
    let data_dir = tempdir().unwrap();
    let samples_file = data_dir.path().join("samples.jsonl");
    let now = chrono::Utc::now();
    let reset = now + chrono::Duration::days(10);
    // An unknown "monthly" window draining for 20 days with no reset in between. Its
    // prognosis regresses over the whole window, which a 7 + 8 day load would cut.
    let samples: Vec<agy_usage::model::Sample> = (0..=20 * 24)
        .map(|h| {
            let ts = now - chrono::Duration::hours(20 * 24 - h);
            // Accelerating burn so a truncated regression gives a different slope.
            let x = h as f64 / (20.0 * 24.0);
            agy_usage::model::Sample {
                ts,
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-monthly".to_string(),
                window: "monthly".to_string(),
                remaining: 1.0 - 0.6 * x * x,
                reset_time: Some(reset),
                disabled: false,
            }
        })
        .collect();
    agy_usage::store::append(&samples_file, &samples).unwrap();
    let expected = agy_usage::forecast::analyze(&samples, 0.10);
    // An unrelated bucket last seen 60 days ago must stay omitted even though the
    // monthly bucket forces a full-history load.
    let stale_ts = now - chrono::Duration::days(60);
    let stale = agy_usage::model::Sample {
        ts: stale_ts,
        group: "Retired Models".to_string(),
        bucket_id: "retired-5h".to_string(),
        window: "5h".to_string(),
        remaining: 0.5,
        reset_time: Some(stale_ts + chrono::Duration::hours(5)),
        disabled: false,
    };
    agy_usage::store::append(&samples_file, std::slice::from_ref(&stale)).unwrap();
    let expected_rate = expected[0].prognosis.rate_per_h.unwrap();

    let out = run_html(data_dir.path(), &["--clock", "24h", "--history-days", "7"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let html = fs::read_to_string(data_dir.path().join("out.html")).unwrap();
    let start = html.find("const data = ").unwrap() + "const data = ".len();
    let data: serde_json::Value = serde_json::Deserializer::from_str(&html[start..])
        .into_iter::<serde_json::Value>()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(
        data["reports"].as_array().unwrap().len(),
        1,
        "{}",
        data["reports"]
    );
    assert!(!html.contains("retired-5h"));
    let rep = &data["reports"][0];
    assert_eq!(rep["bucket_id"], "gemini-monthly");
    let rate = rep["prognosis"]["rate_per_h"].as_f64().unwrap();
    assert!(
        (rate - expected_rate).abs() < 1e-12,
        "rate {rate} != full-history rate {expected_rate}"
    );
    // The displayed series is still limited to --history-days.
    let series = rep["series"].as_array().unwrap();
    assert!(series.len() <= 7 * 24 + 1, "{}", series.len());
}

#[test]
fn cli_status_outputs_all_formats_and_handles_empty_or_broken_pipe() {
    use std::io::Read;
    use std::process::Stdio;

    let bin_path = env!("CARGO_BIN_EXE_agy-usage");
    let empty_dir = tempdir().unwrap();

    // 1. Empty directory produces valid stale Collecting status without failing
    let empty_json = Command::new(bin_path)
        .args([
            "--data-dir",
            &empty_dir.path().display().to_string(),
            "--clock",
            "24h",
            "status",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(empty_json.status.success());
    let parsed_empty: serde_json::Value = serde_json::from_slice(&empty_json.stdout).unwrap();
    assert_eq!(parsed_empty["schema_version"], 1);
    assert_eq!(parsed_empty["stale"], true);
    assert_eq!(parsed_empty["worst_status"], "Collecting");
    assert_eq!(parsed_empty["buckets"].as_array().unwrap().len(), 0);

    let empty_line = Command::new(bin_path)
        .args([
            "--data-dir",
            &empty_dir.path().display().to_string(),
            "--clock",
            "24h",
            "status",
        ])
        .output()
        .unwrap();
    assert!(empty_line.status.success());
    assert_eq!(
        String::from_utf8_lossy(&empty_line.stdout).trim(),
        "agy: no samples"
    );

    // 2. Populated samples: test JSON, waybar, tmux, oneline
    let pop_dir = tempdir().unwrap();
    let now = chrono::Utc::now();
    let reset = now + chrono::Duration::hours(4);
    let samples = vec![
        agy_usage::model::Sample {
            ts: now - chrono::Duration::minutes(30),
            group: "Gemini #(id)".to_string(),
            bucket_id: "g-5h".to_string(),
            window: "5h".to_string(),
            remaining: 0.90,
            reset_time: Some(reset),
            disabled: false,
        },
        agy_usage::model::Sample {
            ts: now - chrono::Duration::minutes(2),
            group: "Gemini #(id)".to_string(),
            bucket_id: "g-5h".to_string(),
            window: "5h".to_string(),
            remaining: 0.25,
            reset_time: Some(reset),
            disabled: false,
        },
    ];
    agy_usage::store::append(&pop_dir.path().join("samples.jsonl"), &samples).unwrap();

    for format in ["oneline", "tmux", "waybar", "json"] {
        let out = Command::new(bin_path)
            .args([
                "--data-dir",
                &pop_dir.path().display().to_string(),
                "--clock",
                "24h",
                "status",
                "--format",
                format,
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "format {format} failed");
        let stdout = String::from_utf8_lossy(&out.stdout);
        match format {
            "json" => {
                let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
                assert_eq!(v["schema_version"], 1);
                assert_eq!(v["stale"], false);
                assert_eq!(v["worst_status"], "WillRunOut");
                assert_eq!(v["buckets"][0]["remaining_pct"], 25.0);
            }
            "waybar" => {
                let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
                assert_eq!(v["percentage"], 25);
                assert_eq!(v["class"], serde_json::json!(["critical"]));
                assert!(v["tooltip"].as_str().unwrap().contains("Gemini #(id) · 5h"));
            }
            "tmux" => {
                assert!(stdout.contains("25%"));
                assert!(!stdout.contains("#("));
            }
            "oneline" => {
                assert!(stdout.contains("Gemini #(id) · 5h: 25%"));
            }
            _ => unreachable!(),
        }
    }

    // 3. Conflicting --json and --format flags rejected cleanly
    let conflict = Command::new(bin_path)
        .args([
            "--data-dir",
            &pop_dir.path().display().to_string(),
            "status",
            "--json",
            "--format",
            "tmux",
        ])
        .output()
        .unwrap();
    assert!(!conflict.status.success());

    // 4. BrokenPipe exits 0 with empty stderr
    let mut child = Command::new(bin_path)
        .args([
            "--data-dir",
            &pop_dir.path().display().to_string(),
            "--clock",
            "24h",
            "status",
            "--json",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdout = child.stdout.take().unwrap();
        let mut byte = [0u8; 1];
        stdout.read_exact(&mut byte).unwrap();
    }
    let pipe_out = child.wait_with_output().unwrap();
    assert!(pipe_out.status.success());
    assert!(pipe_out.stderr.is_empty());
}

#[test]
fn cli_doctor_reports_health_and_exits_nonzero_on_failure() {
    let bin_path = env!("CARGO_BIN_EXE_agy-usage");
    let home_dir = tempdir().unwrap();
    let data_dir = home_dir.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let fake_bin_dir = tempdir().unwrap();
    let fake_agy = fake_bin_dir.path().join("agy");
    fs::write(&fake_agy, "#!/bin/sh\necho '{}'\n").unwrap();
    fs::set_permissions(&fake_agy, fs::Permissions::from_mode(0o755)).unwrap();

    let now = chrono::Utc::now();
    agy_usage::store::append(
        &data_dir.join("samples.jsonl"),
        &[agy_usage::model::Sample {
            ts: now - chrono::Duration::minutes(2),
            group: "Gemini Models".to_string(),
            bucket_id: "g-5h".to_string(),
            window: "5h".to_string(),
            remaining: 0.85,
            reset_time: Some(now + chrono::Duration::hours(4)),
            disabled: false,
        }],
    )
    .unwrap();
    fs::write(data_dir.join("dashboard.html"), "<html>ok</html>").unwrap();

    let ok_out = Command::new(bin_path)
        .args([
            "--data-dir",
            &data_dir.display().to_string(),
            "doctor",
            "--json",
        ])
        .env("HOME", home_dir.path())
        .env("XDG_CONFIG_HOME", home_dir.path().join(".config"))
        .env("PATH", fake_bin_dir.path())
        .env_remove("AGY_BIN")
        .output()
        .unwrap();
    assert!(
        ok_out.status.success(),
        "{}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let ok_json: serde_json::Value = serde_json::from_slice(&ok_out.stdout).unwrap();
    assert_eq!(ok_json["schema_version"], 1);
    assert_eq!(ok_json["healthy"], true);

    // Missing `agy` binary & non-existent data_dir -> unhealthy exit non-zero, still read-only!
    let missing_data = home_dir.path().join("never-created");
    let empty_path = tempdir().unwrap();
    let fail_out = Command::new(bin_path)
        .args([
            "--data-dir",
            &missing_data.display().to_string(),
            "doctor",
            "--json",
        ])
        .env("HOME", home_dir.path())
        .env("XDG_CONFIG_HOME", home_dir.path().join(".config"))
        .env("PATH", empty_path.path())
        .env_remove("AGY_BIN")
        .output()
        .unwrap();
    assert!(!fail_out.status.success());
    assert!(
        !missing_data.exists(),
        "doctor must not create missing data_dir"
    );
    let fail_json: serde_json::Value = serde_json::from_slice(&fail_out.stdout).unwrap();
    assert_eq!(fail_json["healthy"], false);
    assert_eq!(fail_json["checks"][0]["name"], "agy_binary");
    assert_eq!(fail_json["checks"][0]["level"], "fail");
}

#[test]
fn cli_install_timer_validates_interval_minutes_fast() {
    let bin_path = env!("CARGO_BIN_EXE_agy-usage");
    let home_dir = tempdir().unwrap();
    let empty_path = tempdir().unwrap();
    let bad = Command::new(bin_path)
        .args([
            "--data-dir",
            &home_dir.path().join("data").display().to_string(),
            "install-timer",
            "--interval",
            "7",
        ])
        .env("HOME", home_dir.path())
        .env("XDG_CONFIG_HOME", home_dir.path().join(".config"))
        .env("PATH", empty_path.path())
        .env_remove("AGY_BIN")
        .output()
        .unwrap();
    assert!(!bad.status.success());
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(
        stderr.contains("invalid collection interval 7"),
        "unexpected stderr: {stderr}"
    );
    assert!(
        !home_dir.path().join(".config").exists(),
        "invalid interval must fail before creating timer directories"
    );
    assert!(
        !home_dir.path().join("Library").exists(),
        "invalid interval must fail before creating macOS launchd directories"
    );
}

#[test]
fn cli_collect_emits_warning_for_skipped_malformed_enabled_bucket() {
    let bin_path = env!("CARGO_BIN_EXE_agy-usage");
    let script_dir = tempdir().unwrap();
    let data_dir = tempdir().unwrap();
    let fake_agy = script_dir.path().join("fake_agy_warn.sh");
    let payload = r#"{
      "status": "SUCCESS",
      "command": {
        "name": "usage",
        "data": {
          "groups": [
            {
              "name": "Gemini",
              "buckets": [
                { "id": "valid-5h", "window": "5h", "remaining_fraction": 0.8, "reset_time": "2099-01-01T00:00:00Z" },
                { "id": "broken-5h", "window": "5h", "remaining_fraction": null, "reset_time": null }
              ]
            }
          ]
        }
      }
    }"#;
    let payload_file = script_dir.path().join("payload.json");
    fs::write(&payload_file, payload).unwrap();
    fs::write(
        &fake_agy,
        format!("#!/bin/sh\ncat \"{}\"\n", payload_file.display()),
    )
    .unwrap();
    fs::set_permissions(&fake_agy, fs::Permissions::from_mode(0o755)).unwrap();

    let out = Command::new(bin_path)
        .args([
            "--data-dir",
            &data_dir.path().display().to_string(),
            "--clock",
            "24h",
            "collect",
        ])
        .env("AGY_BIN", &fake_agy)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("warning:") && stderr.contains("broken-5h"),
        "expected warning for broken-5h in stderr, got: {stderr}"
    );
    let lines: Vec<_> = fs::read_to_string(data_dir.path().join("samples.jsonl"))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines.len(), 1);
}

#[cfg(unix)]
#[test]
fn cli_doctor_and_status_succeed_on_readonly_data_dir_without_lockfile() {
    let bin_path = env!("CARGO_BIN_EXE_agy-usage");
    let home_dir = tempdir().unwrap();
    let data_dir = home_dir.path().join("ro-data");
    fs::create_dir_all(&data_dir).unwrap();

    let fake_bin_dir = tempdir().unwrap();
    let fake_agy = fake_bin_dir.path().join("agy");
    fs::write(&fake_agy, "#!/bin/sh\necho '{}'\n").unwrap();
    fs::set_permissions(&fake_agy, fs::Permissions::from_mode(0o755)).unwrap();

    let now = chrono::Utc::now();
    let sample = agy_usage::model::Sample {
        ts: now - chrono::Duration::minutes(2),
        group: "Gemini Models".to_string(),
        bucket_id: "g-5h".to_string(),
        window: "5h".to_string(),
        remaining: 0.72,
        reset_time: Some(now + chrono::Duration::hours(4)),
        disabled: false,
    };
    fs::write(
        data_dir.join("samples.jsonl"),
        serde_json::to_string(&sample).unwrap() + "\n",
    )
    .unwrap();
    fs::write(data_dir.join("dashboard.html"), "<html>ok</html>").unwrap();
    assert!(!data_dir.join("samples.lock").exists());

    fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o555)).unwrap();

    let status_out = Command::new(bin_path)
        .args([
            "--data-dir",
            &data_dir.display().to_string(),
            "--clock",
            "24h",
            "status",
            "--json",
        ])
        .output()
        .unwrap();
    let doctor_out = Command::new(bin_path)
        .args([
            "--data-dir",
            &data_dir.display().to_string(),
            "doctor",
            "--json",
        ])
        .env("HOME", home_dir.path())
        .env("XDG_CONFIG_HOME", home_dir.path().join(".config"))
        .env("PATH", fake_bin_dir.path())
        .env_remove("AGY_BIN")
        .output()
        .unwrap();

    fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(
        status_out.status.success(),
        "{}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    let status_json: serde_json::Value = serde_json::from_slice(&status_out.stdout).unwrap();
    assert_eq!(status_json["buckets"][0]["remaining_pct"], 72.0);

    assert!(
        doctor_out.status.success(),
        "{}",
        String::from_utf8_lossy(&doctor_out.stderr)
    );
    let doctor_json: serde_json::Value = serde_json::from_slice(&doctor_out.stdout).unwrap();
    assert_eq!(doctor_json["healthy"], true);
    assert!(!data_dir.join("samples.lock").exists());
}

#[test]
fn cli_rejects_invalid_tight_threshold_values() {
    let bin_path = env!("CARGO_BIN_EXE_agy-usage");
    let data_dir = tempdir().unwrap();
    for bad in [
        "--tight-threshold=-0.1",
        "--tight-threshold=1.5",
        "--tight-threshold=NaN",
    ] {
        let out = Command::new(bin_path)
            .args([
                "--data-dir",
                &data_dir.path().display().to_string(),
                bad,
                "status",
                "--json",
            ])
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "expected {bad} to fail, stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("tight-threshold"),
            "unexpected stderr for {bad}: {stderr}"
        );
    }
}

#[test]
fn cli_status_waybar_12h_all_disabled_and_control_char_sanitization() {
    let bin_path = env!("CARGO_BIN_EXE_agy-usage");
    let data_dir = tempdir().unwrap();
    let now = chrono::Utc::now();

    // 1. --clock 12h status --format waybar formats tooltip timestamps with AM/PM.
    let active_sample = agy_usage::model::Sample {
        ts: now - chrono::Duration::minutes(2),
        group: "Evil\x1b[31m\nGroup".to_string(),
        bucket_id: "g-5h".to_string(),
        window: "5h".to_string(),
        remaining: 0.72,
        reset_time: Some(now + chrono::Duration::hours(4)),
        disabled: false,
    };
    fs::write(
        data_dir.path().join("samples.jsonl"),
        serde_json::to_string(&active_sample).unwrap() + "\n",
    )
    .unwrap();

    let waybar_out = Command::new(bin_path)
        .args([
            "--data-dir",
            &data_dir.path().display().to_string(),
            "--clock",
            "12h",
            "status",
            "--format",
            "waybar",
        ])
        .output()
        .unwrap();
    assert!(
        waybar_out.status.success(),
        "{}",
        String::from_utf8_lossy(&waybar_out.stderr)
    );
    let payload: serde_json::Value = serde_json::from_slice(&waybar_out.stdout).unwrap();
    let tooltip = payload["tooltip"].as_str().unwrap();
    assert!(
        tooltip.contains("AM") || tooltip.contains("PM"),
        "expected 12h clock in tooltip: {tooltip}"
    );
    assert!(
        !tooltip.contains('\x1b'),
        "control char leaked into waybar tooltip: {tooltip:?}"
    );

    let oneline_out = Command::new(bin_path)
        .args([
            "--data-dir",
            &data_dir.path().display().to_string(),
            "status",
            "--format",
            "oneline",
        ])
        .output()
        .unwrap();
    assert!(oneline_out.status.success());
    let oneline = String::from_utf8_lossy(&oneline_out.stdout);
    assert_eq!(oneline.trim_end().lines().count(), 1);
    assert!(!oneline.contains('\x1b'));

    // 2. All-disabled store surfaces disabled status cleanly.
    let disabled_dir = tempdir().unwrap();
    let dis_sample = agy_usage::model::Sample {
        ts: now - chrono::Duration::minutes(1),
        group: "Claude and GPT".to_string(),
        bucket_id: "c-5h".to_string(),
        window: "5h".to_string(),
        remaining: 1.0,
        reset_time: None,
        disabled: true,
    };
    fs::write(
        disabled_dir.path().join("samples.jsonl"),
        serde_json::to_string(&dis_sample).unwrap() + "\n",
    )
    .unwrap();

    let dis_json_out = Command::new(bin_path)
        .args([
            "--data-dir",
            &disabled_dir.path().display().to_string(),
            "status",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(dis_json_out.status.success());
    let dis_json: serde_json::Value = serde_json::from_slice(&dis_json_out.stdout).unwrap();
    assert_eq!(dis_json["worst_status"], "Disabled");

    let dis_waybar_out = Command::new(bin_path)
        .args([
            "--data-dir",
            &disabled_dir.path().display().to_string(),
            "status",
            "--format",
            "waybar",
        ])
        .output()
        .unwrap();
    assert!(dis_waybar_out.status.success());
    let dis_waybar: serde_json::Value = serde_json::from_slice(&dis_waybar_out.stdout).unwrap();
    assert!(
        dis_waybar["class"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "disabled")
    );
}

#[test]
fn cli_doctor_human_output_and_unreadable_files() {
    let bin_path = env!("CARGO_BIN_EXE_agy-usage");
    let home_dir = tempdir().unwrap();
    let data_dir = home_dir.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let fake_bin_dir = tempdir().unwrap();
    let fake_agy = fake_bin_dir.path().join("agy");
    fs::write(&fake_agy, "#!/bin/sh\necho '{}'\n").unwrap();
    #[cfg(unix)]
    fs::set_permissions(&fake_agy, fs::Permissions::from_mode(0o755)).unwrap();

    let human_out = Command::new(bin_path)
        .args(["--data-dir", &data_dir.display().to_string(), "doctor"])
        .env("HOME", home_dir.path())
        .env("XDG_CONFIG_HOME", home_dir.path().join(".config"))
        .env("PATH", fake_bin_dir.path())
        .env_remove("AGY_BIN")
        .output()
        .unwrap();
    assert!(human_out.status.success());
    let human = String::from_utf8_lossy(&human_out.stdout);
    assert!(human.contains("[OK] agy_binary"));
    assert!(human.contains("Doctor summary: healthy"));

    #[cfg(unix)]
    {
        let samples = data_dir.join("samples.jsonl");
        fs::write(&samples, "{}\n").unwrap();
        fs::set_permissions(&samples, fs::Permissions::from_mode(0o000)).unwrap();

        let locked_timer_dir = home_dir.path().join(".config").join("systemd").join("user");
        fs::create_dir_all(&locked_timer_dir).unwrap();
        let service = locked_timer_dir.join("agy-usage.service");
        let timer_unit = locked_timer_dir.join("agy-usage.timer");
        fs::write(&service, "[Service]\n").unwrap();
        fs::write(&timer_unit, "[Timer]\nOnCalendar=*:0/5\n").unwrap();
        fs::set_permissions(&timer_unit, fs::Permissions::from_mode(0o000)).unwrap();

        let unreadable_enforced = fs::read_to_string(&samples).is_err();
        if unreadable_enforced {
            let fail_out = Command::new(bin_path)
                .args(["--data-dir", &data_dir.display().to_string(), "doctor"])
                .env("HOME", home_dir.path())
                .env("XDG_CONFIG_HOME", home_dir.path().join(".config"))
                .env("PATH", fake_bin_dir.path())
                .env_remove("AGY_BIN")
                .output()
                .unwrap();
            assert!(!fail_out.status.success());
            let stdout = String::from_utf8_lossy(&fail_out.stdout);
            assert!(stdout.contains("[FAIL] samples_store"), "got:\n{stdout}");
            #[cfg(not(target_os = "macos"))]
            assert!(stdout.contains("[FAIL] timer"), "got:\n{stdout}");
            assert!(stdout.contains("Doctor summary: unhealthy"));
        }

        fs::set_permissions(&samples, fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&timer_unit, fs::Permissions::from_mode(0o644)).unwrap();
    }
}

#[test]
fn cli_broken_pipe_and_unterminated_append_hardening() {
    use std::process::Stdio;

    let bin_path = env!("CARGO_BIN_EXE_agy-usage");
    let root = tempdir().unwrap();
    let data_dir = root.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let fake_agy = root.path().join("fake_agy.sh");
    let fixture_path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/usage.json");
    fs::write(&fake_agy, format!("#!/bin/sh\ncat \"{fixture_path}\"\n")).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&fake_agy, fs::Permissions::from_mode(0o755)).unwrap();

    // 1. Seed samples.jsonl with an unterminated corrupt line (`partial:true` without trailing `\n`)
    //    and confirm `collect` writes cleanly on a new line so all 4 newly collected buckets load.
    let samples_path = data_dir.join("samples.jsonl");
    fs::write(
        &samples_path,
        r#"{"ts":"2026-11-13T10:00:00Z","partial":true"#,
    )
    .unwrap();

    let (pipe_rx, pipe_tx) = std::io::pipe().unwrap();
    drop(pipe_rx);
    let collect_pipe = Command::new(bin_path)
        .args(["--data-dir", &data_dir.display().to_string(), "collect"])
        .env("AGY_BIN", &fake_agy)
        .stdout(Stdio::from(pipe_tx))
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        collect_pipe.status.success(),
        "collect failed on closed stdout pipe: {:?}\nstderr: {}",
        collect_pipe.status,
        String::from_utf8_lossy(&collect_pipe.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&collect_pipe.stderr).contains("panicked"),
        "unexpected panic on collect closed pipe"
    );
    assert!(data_dir.join("dashboard.html").exists());

    let loaded = agy_usage::store::load(&samples_path).unwrap();
    assert_eq!(loaded.skipped, 1);
    assert_eq!(loaded.samples.len(), 4);

    // 2. Closed stdout pipe on `show --once` and `html` must exit 0 with no panic.
    let out_html = root.path().join("out.html");
    for args in [
        vec![
            "--data-dir",
            &data_dir.display().to_string(),
            "show",
            "--once",
        ],
        vec![
            "--data-dir",
            &data_dir.display().to_string(),
            "html",
            "--out",
            &out_html.display().to_string(),
        ],
    ] {
        let (rx, tx) = std::io::pipe().unwrap();
        drop(rx);
        let res = Command::new(bin_path)
            .args(&args)
            .stdout(Stdio::from(tx))
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&res.stderr);
        assert!(
            res.status.success(),
            "command {args:?} failed on closed pipe: {:?}\nstderr: {stderr}",
            res.status
        );
        assert!(
            !stderr.contains("panicked"),
            "command {args:?} panicked on closed pipe: {stderr}"
        );
    }
    assert!(out_html.exists());
}

#[test]
fn cli_collect_and_status_recover_from_exhausted_to_100_when_reset_time_omitted() {
    let bin_path = env!("CARGO_BIN_EXE_agy-usage");
    let root = tempdir().unwrap();
    let data_dir = root.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let samples_path = data_dir.join("samples.jsonl");

    // Seed pre-reset samples: exhausted 3p-weekly (0%) and disabled 3p-5h.
    let now = chrono::Utc::now();
    let expired_reset = now - chrono::Duration::minutes(5);
    let seed_ts = now - chrono::Duration::minutes(10);
    agy_usage::store::append(
        &samples_path,
        &[
            agy_usage::model::Sample {
                ts: seed_ts,
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.0,
                reset_time: Some(expired_reset),
                disabled: false,
            },
            agy_usage::model::Sample {
                ts: seed_ts,
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-5h".to_string(),
                window: "5h".to_string(),
                remaining: 1.0,
                reset_time: None,
                disabled: true,
            },
        ],
    )
    .unwrap();

    // Fake agy returning post-reset untouched 100% buckets with omitted/null reset_time.
    let payload_file = root.path().join("usage_reset.json");
    fs::write(
        &payload_file,
        r#"{
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                {
                                    "id": "3p-weekly",
                                    "window": "weekly",
                                    "remaining_fraction": 1
                                },
                                {
                                    "id": "3p-5h",
                                    "window": "5h",
                                    "remaining_fraction": 1,
                                    "reset_time": null
                                }
                            ]
                        }
                    ]
                }
            }
        }"#,
    )
    .unwrap();
    let fake_agy = root.path().join("fake_agy.sh");
    fs::write(
        &fake_agy,
        format!("#!/bin/sh\ncat \"{}\"\n", payload_file.display()),
    )
    .unwrap();
    fs::set_permissions(&fake_agy, fs::Permissions::from_mode(0o755)).unwrap();

    let collect_out = Command::new(bin_path)
        .args([
            "--data-dir",
            &data_dir.display().to_string(),
            "--clock",
            "24h",
            "collect",
        ])
        .env("AGY_BIN", &fake_agy)
        .output()
        .unwrap();
    assert!(
        collect_out.status.success(),
        "collect failed: {}",
        String::from_utf8_lossy(&collect_out.stderr)
    );
    let collect_stderr = String::from_utf8_lossy(&collect_out.stderr);
    assert!(
        !collect_stderr.contains("warning:"),
        "expected zero warnings for untouched reset_time-less buckets, got: {collect_stderr}"
    );
    assert!(
        String::from_utf8_lossy(&collect_out.stdout).contains("collected 2 buckets"),
        "expected 2 buckets collected"
    );

    let status_out = Command::new(bin_path)
        .args([
            "--data-dir",
            &data_dir.display().to_string(),
            "--clock",
            "24h",
            "status",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        status_out.status.success(),
        "status failed: {}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    let val: serde_json::Value = serde_json::from_slice(&status_out.stdout).unwrap();
    assert_eq!(val["worst_status"], "OnTrack");
    assert_eq!(val["stale"], false);
    let buckets = val["buckets"].as_array().unwrap();
    assert_eq!(buckets.len(), 2);
    for b in buckets {
        assert_eq!(b["remaining"], 1.0);
        assert_eq!(b["remaining_pct"], 100.0);
        assert_eq!(b["status"], "OnTrack");
        assert!(b["reset_time"].is_null());
    }

    let show_out = Command::new(bin_path)
        .args([
            "--data-dir",
            &data_dir.display().to_string(),
            "--clock",
            "24h",
            "show",
            "--once",
        ])
        .output()
        .unwrap();
    assert!(
        show_out.status.success(),
        "show --once failed: {}",
        String::from_utf8_lossy(&show_out.stderr)
    );
    let show_text = String::from_utf8_lossy(&show_out.stdout);
    assert!(
        show_text.contains("100% left"),
        "expected 100% left in:\n{show_text}"
    );
    assert!(
        !show_text.contains("disabled"),
        "should not remain disabled:\n{show_text}"
    );

    // Generated dashboard.html must also reflect 100% / OnTrack with null reset_time
    // and exclude the pre-reset disabled 3p-5h placeholder from its series.
    let html_text = fs::read_to_string(data_dir.join("dashboard.html")).unwrap();
    let json_start = html_text.find("const data = ").unwrap() + "const data = ".len();
    let json_end = html_text[json_start..].find(";\n").unwrap();
    let dash_val: serde_json::Value =
        serde_json::from_str(&html_text[json_start..json_start + json_end]).unwrap();
    let dash_reports = dash_val["reports"].as_array().unwrap();
    assert_eq!(dash_reports.len(), 2);
    for r in dash_reports {
        assert_eq!(r["prognosis"]["remaining_now"], 1.0);
        assert_eq!(r["prognosis"]["status"], "OnTrack");
        assert!(r["prognosis"]["reset_time"].is_null());
    }
    let five_h_dash = dash_reports
        .iter()
        .find(|r| r["bucket_id"] == "3p-5h")
        .unwrap();
    assert_eq!(
        five_h_dash["series"].as_array().unwrap().len(),
        1,
        "pre-reset disabled 3p-5h sample must be excluded from dashboard series"
    );
}
