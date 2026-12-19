//! Line-ending guard for Sawyer-owned prompts.

#[cfg(test)]
mod platform_tests {
    /// Every file under `crates/*/prompts/` is embedded verbatim with `include_str!`.
    /// A CRLF checkout breaks exact-text prompt tests and adds bytes to prompts.
    #[test]
    fn prompt_files_are_lf_only() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|e| e == "md") {
                    out.push(path);
                }
            }
        }

        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut roots = vec![manifest_dir.join("prompts")];
        if let Some(crates_dir) = manifest_dir.parent() {
            if let Ok(entries) = std::fs::read_dir(crates_dir) {
                for entry in entries.flatten() {
                    let prompts_dir = entry.path().join("prompts");
                    if prompts_dir.is_dir() && !roots.contains(&prompts_dir) {
                        roots.push(prompts_dir);
                    }
                }
            }
        }

        let mut files = Vec::new();
        for root in &roots {
            walk(root, &mut files);
        }
        assert!(!files.is_empty(), "no prompt files found under {roots:?}");
        for path in files {
            let text = std::fs::read_to_string(&path).expect("read prompt file");
            assert!(
                !text.contains('\r'),
                "{} contains a CR byte; check .gitattributes",
                path.display()
            );
        }
    }
}
