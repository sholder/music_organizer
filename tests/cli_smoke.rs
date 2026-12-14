use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_music_organizer"))
}

#[test]
fn help_lists_all_three_subcommands() {
    let output = bin().arg("--help").output().expect("run --help");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("analyze"));
    assert!(stdout.contains("plan"));
    assert!(stdout.contains("execute"));
}

#[test]
fn analyze_without_sources_exits_with_code_2() {
    let output = bin().arg("analyze").output().expect("run analyze");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--takeout"));
}

#[test]
fn plan_with_invalid_unsorted_dir_exits_with_code_2() {
    let output = bin()
        .args([
            "plan",
            "--analysis",
            "analysis.json",
            "--target-root",
            "Unified",
            "--unsorted-dir",
            "../escape",
        ])
        .output()
        .expect("run plan");
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn missing_required_clap_argument_exits_with_code_2() {
    let output = bin().arg("execute").output().expect("run execute");
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn analyze_with_nonexistent_source_exits_with_code_2() {
    let output = bin()
        .args(["analyze", "--takeout", "definitely_nonexistent_takeout_dir"])
        .output()
        .expect("run analyze");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("does not exist"));
}

#[test]
fn plan_with_missing_analysis_file_exits_with_code_2() {
    let output = bin()
        .args([
            "plan",
            "--analysis",
            "definitely_missing_analysis.json",
            "--target-root",
            "Unified",
        ])
        .output()
        .expect("run plan");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("failed to read input file"));
}

#[test]
fn execute_with_missing_plan_exits_with_code_2() {
    let output = bin()
        .args(["execute", "--plan", "definitely_missing_plan.json"])
        .output()
        .expect("run execute");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("failed to read input file"));
}
