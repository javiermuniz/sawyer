//! Keep process construction in the code that applies the provider key policy.
use regex::Regex;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read source directory") {
        let entry = entry.expect("source file entry");
        if entry.file_type().expect("source file type").is_dir() {
            sources(&entry.path(), out);
        } else if entry.path().extension().is_some_and(|ext| ext == "rs") {
            out.push(entry.path());
        }
    }
}

fn constructors(text: &str) -> Vec<String> {
    let aliases = Regex::new(r"\bCommand\s+as\s+(\w+)").expect("alias pattern");
    let mut names = BTreeSet::from(["Command"]);
    names.extend(
        aliases
            .captures_iter(text)
            .map(|c| c.get(1).expect("alias name").as_str()),
    );
    let pattern = format!(
        r"\b(?:{})\s*::\s*new\s*\(",
        names.into_iter().collect::<Vec<_>>().join("|")
    );
    Regex::new(&pattern)
        .expect("command constructor pattern")
        .find_iter(text)
        .map(|m| {
            text[m.start()..]
                .lines()
                .next()
                .expect("constructor line")
                .trim()
                .to_owned()
        })
        .collect()
}

#[test]
fn production_process_constructors_are_in_native_env() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for entry in fs::read_dir(crates).unwrap() {
        let src = entry.unwrap().path().join("src");
        if src.is_dir() {
            sources(&src, &mut files);
        }
    }
    for file in files {
        let name = file.file_name().unwrap().to_string_lossy();
        if name.ends_with("_tests.rs") || name == "headless_measurement.rs" {
            continue;
        }
        let text = fs::read_to_string(&file).unwrap();
        if !text.contains("Command") {
            continue;
        }
        let found = constructors(&text);
        if file.ends_with("tools/src/native_env.rs") {
            // One helper constructor and the two platform shell builders. The
            // shell builder applies the exclusion after ExecOptions overrides.
            assert_eq!(
                found,
                [
                    "Command::new(program);",
                    "Command::new(\"cmd\");",
                    "Command::new(preferred_shell());"
                ]
            );
        } else {
            assert!(
                found.is_empty(),
                "route new processes in {} through the credential policy: {found:?}",
                file.display()
            );
        }
    }
}

#[test]
fn a_new_spawn_outside_the_policy_is_detected() {
    assert_eq!(
        constructors("use tokio::process::Command as Shell;\nShell :: new (\"sh\").spawn();").len(),
        1
    );
}
