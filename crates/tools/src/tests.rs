//! Tests for the native env and the read/bash/write/edit tools. They use real
//! temp dirs, so they run on a tokio runtime (`#[tokio::test]`).

use std::sync::Arc;

use serde_json::json;
use tempfile::tempdir;

use crate::ExecutionEnv;
use crate::{AgentTool, AgentToolResult, ToolExecutionMode};
use sawyer_ai::InputContent;

use crate::{BashTool, EditTool, FindTool, GrepTool, LsTool, NativeEnv, ReadTool, WriteTool};

fn env(dir: &std::path::Path) -> Arc<dyn ExecutionEnv> {
    Arc::new(NativeEnv::new(dir))
}

fn text_of(result: &AgentToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|c| match c {
            InputContent::Text(t) => Some(t.text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

#[test]
fn local_tool_definitions_stay_compact() {
    // Measure the shared definitions before providers add their own fields.
    let definitions: Vec<_> = crate::local_tools(env(std::path::Path::new(".")))
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name(),
                "description": tool.description(),
                "parameters": tool.parameters(),
            })
        })
        .collect();
    assert_eq!(definitions.len(), 7);
    let bytes = serde_json::to_vec(&definitions).unwrap().len();
    assert!(bytes <= 3400, "local tool definitions: {bytes} bytes");
}

#[test]
fn search_descriptions_distinguish_hidden_files() {
    let e = env(std::path::Path::new("."));
    assert!(FindTool::new(e.clone())
        .description()
        .contains("Skip dotfiles"));
    assert!(GrepTool::new(e).description().contains("Include dotfiles"));
}

#[tokio::test]
async fn write_then_read_roundtrip() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());

    WriteTool::new(e.clone())
        .execute(
            "1",
            json!({ "path": "sub/a.txt", "content": "hello\nworld" }),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(dir.path().join("sub/a.txt").exists());

    let read = ReadTool::new(e.clone())
        .execute("2", json!({ "path": "sub/a.txt" }), None, None)
        .await
        .unwrap();
    assert_eq!(text_of(&read), "hello\nworld");
}

#[tokio::test]
async fn read_resolves_macos_screenshot_narrow_space() {
    // macOS screenshots put a NARROW NO-BREAK SPACE (U+202F) before AM/PM, but
    // models routinely "tidy" it into a plain ASCII space. The file exists only
    // under the U+202F name; read must still find it via the resolution ladder.
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    let on_disk = "Screenshot 2026-06-20 at 3.57.53\u{202f}PM.txt";
    std::fs::write(dir.path().join(on_disk), "shot").unwrap();

    let read = ReadTool::new(e.clone())
        .execute(
            "1",
            json!({ "path": "Screenshot 2026-06-20 at 3.57.53 PM.txt" }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(text_of(&read), "shot");
}

#[tokio::test]
async fn edit_resolves_macos_screenshot_narrow_space_in_place() {
    // Edit reads, then writes back to the same resolved path: the U+202F file is
    // modified in place — no stray ASCII-space copy is created.
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    let on_disk = "note 9.00.00\u{202f}AM.txt";
    std::fs::write(dir.path().join(on_disk), "before").unwrap();

    EditTool::new(e.clone())
        .execute(
            "1",
            json!({
                "path": "note 9.00.00 AM.txt",
                "edits": [{ "oldText": "before", "newText": "after" }]
            }),
            None,
            None,
        )
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(dir.path().join(on_disk)).unwrap(),
        "after"
    );
    assert!(!dir.path().join("note 9.00.00 AM.txt").exists());
}

#[tokio::test]
async fn read_missing_path_still_errors_against_named_path() {
    // No variant matches a genuinely-missing file: the error is surfaced (the
    // fallback ladder must not swallow real misses).
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    let err = ReadTool::new(e)
        .execute("1", json!({ "path": "does/not/exist.txt" }), None, None)
        .await;
    assert!(err.is_err());
}

#[tokio::test]
async fn read_offset_and_limit() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    WriteTool::new(e.clone())
        .execute(
            "1",
            json!({ "path": "f.txt", "content": "l1\nl2\nl3\nl4\nl5" }),
            None,
            None,
        )
        .await
        .unwrap();

    let read = ReadTool::new(e.clone())
        .execute(
            "2",
            json!({ "path": "f.txt", "offset": 2, "limit": 2 }),
            None,
            None,
        )
        .await
        .unwrap();
    let text = text_of(&read);
    // The selected window comes first, followed by a continuation hint.
    assert!(text.starts_with("l2\nl3"));
    assert!(text.contains("more lines in file. Use offset=4"));
}

#[tokio::test]
async fn read_truncates_long_files() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    let content = (0..3000)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    WriteTool::new(e.clone())
        .execute(
            "1",
            json!({ "path": "big.txt", "content": content }),
            None,
            None,
        )
        .await
        .unwrap();

    let read = ReadTool::new(e.clone())
        .execute("2", json!({ "path": "big.txt" }), None, None)
        .await
        .unwrap();
    let text = text_of(&read);
    assert!(text.contains("[Showing lines 1-2000 of 3000. Use offset=2001 to continue.]"));
}

#[tokio::test]
async fn read_offset_beyond_eof_errors() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    WriteTool::new(e.clone())
        .execute(
            "1",
            json!({ "path": "f.txt", "content": "a\nb\nc" }),
            None,
            None,
        )
        .await
        .unwrap();

    let err = ReadTool::new(e)
        .execute("2", json!({ "path": "f.txt", "offset": 99 }), None, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("beyond end of file"));
}

#[tokio::test]
async fn read_returns_image_block_for_png() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    // Minimal still-PNG: signature + IHDR length(13) + "IHDR" + payload.
    let mut png: Vec<u8> = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    png.extend_from_slice(&[0, 0, 0, 13]);
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&[0u8; 13]);
    tokio::fs::write(dir.path().join("img.png"), &png)
        .await
        .unwrap();

    let read = ReadTool::new(e)
        .execute("1", json!({ "path": "img.png" }), None, None)
        .await
        .unwrap();
    let has_image = read.content.iter().any(|c| match c {
        InputContent::Image(img) => {
            img.mime_type == "image/png"
                && base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &img.data)
                    .unwrap()
                    == png
        }
        _ => false,
    });
    assert!(has_image, "expected an image content block");
    assert!(text_of(&read).contains("Read image file [image/png]"));
}

#[tokio::test]
async fn read_counts_lossy_bytes_and_keeps_whole_lines() {
    let dir = tempdir().unwrap();
    let mut bytes = b"ok\r\n".to_vec();
    bytes.extend(vec![0xff; 1024 * 1024]);
    bytes.extend_from_slice(b"\nlast\n");
    std::fs::write(dir.path().join("long"), bytes).unwrap();
    let tool = ReadTool::new(env(dir.path()));
    for (offset, expected) in [
        (
            1,
            "ok\n\n[Showing lines 1-1 of 4 (50.0KB limit). Use offset=2 to continue.]",
        ),
        (
            2,
            "[Line 2 is 3.0MB, exceeds 50.0KB limit. Use bash: sed -n '2p' long | head -c 51200]",
        ),
        (3, "last"),
        (4, ""),
    ] {
        let result = tool
            .execute("1", json!({"path":"long", "offset":offset}), None, None)
            .await
            .unwrap();
        assert_eq!(text_of(&result), expected);
    }
}

#[tokio::test]
async fn read_animated_png_after_ancillary_chunk_as_text() {
    let dir = tempdir().unwrap();
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    bytes.resize(33, 0);
    bytes.extend_from_slice(b"\0\0\0\0tEXt\0\0\0\0");
    bytes.extend_from_slice(&72000u32.to_be_bytes());
    bytes.extend_from_slice(b"tEXt");
    bytes.resize(bytes.len() + 72004, b'a');
    bytes.extend_from_slice(b"\0\0\0\x08acTL\nlast");
    std::fs::write(dir.path().join("animation"), bytes).unwrap();
    let result = ReadTool::new(env(dir.path()))
        .execute("1", json!({"path":"animation", "offset":4}), None, None)
        .await
        .unwrap();
    assert_eq!(text_of(&result), "last");
}

#[tokio::test]
async fn platform_read_png_stops_at_invalid_chunk_type() {
    let dir = tempdir().unwrap();
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    bytes.resize(33, 0);
    bytes.extend_from_slice(b"\0\0\0\0tE0t\0\0\0\0");
    bytes.extend_from_slice(b"\0\0\0\x08acTL");
    assert_eq!(
        crate::mime::detect_supported_image_mime_type(&bytes),
        Some("image/png")
    );
    tokio::fs::write(dir.path().join("partial.png"), bytes)
        .await
        .unwrap();
    let result = ReadTool::new(env(dir.path()))
        .execute("1", json!({"path":"partial.png"}), None, None)
        .await
        .unwrap();
    assert!(text_of(&result).contains("Read image file [image/png]"));
}

#[tokio::test]
async fn bash_success_has_no_exit_footer() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    let result = BashTool::new(e)
        .execute("1", json!({ "command": "echo hello" }), None, None)
        .await
        .unwrap();
    let text = text_of(&result);
    assert_eq!(text.trim(), "hello");
    assert!(!text.contains("Exit code"));
}

#[tokio::test]
async fn bash_nonzero_exit_is_error_with_output() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    // Same behavior, per-platform syntax: `;` is not a command separator on cmd.
    let command = if cfg!(windows) {
        "echo out& echo err 1>&2& exit 3"
    } else {
        "echo out; echo err 1>&2; exit 3"
    };
    let err = BashTool::new(e)
        .execute("1", json!({ "command": command }), None, None)
        .await
        .unwrap_err();
    let text = err.to_string();
    assert!(text.contains("out"));
    assert!(text.contains("err"));
    assert!(text.contains("Command exited with code 3"));
}

#[tokio::test]
async fn bash_timeout_returns_partial_output() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    // cmd has no `sleep`, and `timeout.exe` needs console stdin (ours is
    // null); a long ping to loopback is the portable cmd idiom for sleeping.
    let command = if cfg!(windows) {
        "echo early& ping -n 31 127.0.0.1 > nul"
    } else {
        "echo early; sleep 30"
    };
    let err = BashTool::new(e)
        .execute("1", json!({ "command": command, "timeout": 1 }), None, None)
        .await
        .unwrap_err();
    let text = err.to_string();
    assert!(text.contains("early"), "partial output should be preserved");
    assert!(text.contains("timed out after 1 seconds"));
}

#[tokio::test]
async fn bash_streams_partial_output_via_on_update() {
    use futures::channel::mpsc;
    use futures::{FutureExt, StreamExt};

    let dir = tempdir().unwrap();
    let e = env(dir.path());
    let (tx, mut rx) = mpsc::unbounded();
    let res = BashTool::new(e)
        .execute("1", json!({ "command": "echo streamed" }), None, Some(tx))
        .await
        .unwrap();
    assert!(text_of(&res).contains("streamed"));

    // At least one progress snapshot was emitted while the command ran.
    let mut got_partial = false;
    while let Some(partial) = rx.next().now_or_never().flatten() {
        if text_of(&partial).contains("streamed") {
            got_partial = true;
        }
    }
    assert!(got_partial, "expected a streamed partial update");
}

/// Output past the env's capture cap: the result names the omitted output and
/// still ends with the last lines the command wrote.
#[cfg(unix)]
#[tokio::test]
async fn bash_reports_output_the_env_did_not_keep() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    let result = BashTool::new(e)
        .execute(
            "1",
            json!({ "command": "yes line | head -c 4000000; echo LAST" }),
            None,
            None,
        )
        .await
        .unwrap();
    let text = text_of(&result);
    assert!(text.len() < 60 * 1024, "{} bytes", text.len());
    assert!(text.contains("line\nLAST\n\n[Showing the last "));
    assert!(text.ends_with(
        "lines of 3.8MB of output (50KB/2000-line limit). Earlier output was omitted.]"
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn bash_short_output_keeps_the_old_line_footer() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    let result = BashTool::new(e)
        .execute("1", json!({ "command": "seq 1 2500" }), None, None)
        .await
        .unwrap();
    let text = text_of(&result);
    assert!(
        text.contains("2500\n\n[Showing lines 501-2500 of 2500 (50KB/2000-line limit).]"),
        "{text:.200}"
    );
}

#[tokio::test]
async fn edit_replaces_unique_text() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    WriteTool::new(e.clone())
        .execute(
            "1",
            json!({ "path": "c.txt", "content": "foo bar baz" }),
            None,
            None,
        )
        .await
        .unwrap();

    let edit = EditTool::new(e.clone())
        .execute(
            "2",
            json!({ "path": "c.txt", "edits": [{ "oldText": "bar", "newText": "BAR" }] }),
            None,
            None,
        )
        .await
        .unwrap();
    // The result carries a diff + first changed line in details.
    assert!(edit.details.get("firstChangedLine").is_some());
    assert!(edit.details.get("diff").is_some());

    let read = ReadTool::new(e)
        .execute("3", json!({ "path": "c.txt" }), None, None)
        .await
        .unwrap();
    assert_eq!(text_of(&read), "foo BAR baz");
}

#[tokio::test]
async fn edit_accepts_edits_as_json_string() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    WriteTool::new(e.clone())
        .execute(
            "1",
            json!({ "path": "c.txt", "content": "alpha" }),
            None,
            None,
        )
        .await
        .unwrap();

    // Some models send `edits` as a JSON-encoded string.
    EditTool::new(e.clone())
        .execute(
            "2",
            json!({ "path": "c.txt", "edits": "[{\"oldText\":\"alpha\",\"newText\":\"beta\"}]" }),
            None,
            None,
        )
        .await
        .unwrap();

    let read = ReadTool::new(e)
        .execute("3", json!({ "path": "c.txt" }), None, None)
        .await
        .unwrap();
    assert_eq!(text_of(&read), "beta");
}

#[tokio::test]
async fn edit_accepts_legacy_top_level_old_new_text() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    WriteTool::new(e.clone())
        .execute(
            "1",
            json!({ "path": "c.txt", "content": "one two" }),
            None,
            None,
        )
        .await
        .unwrap();

    EditTool::new(e.clone())
        .execute(
            "2",
            json!({ "path": "c.txt", "oldText": "two", "newText": "three" }),
            None,
            None,
        )
        .await
        .unwrap();

    let read = ReadTool::new(e)
        .execute("3", json!({ "path": "c.txt" }), None, None)
        .await
        .unwrap();
    assert_eq!(text_of(&read), "one three");
}

#[tokio::test]
async fn edit_strips_bom_before_matching() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    // File begins with a UTF-8 BOM; oldText does not include it.
    tokio::fs::write(dir.path().join("c.txt"), "\u{FEFF}hello world")
        .await
        .unwrap();

    EditTool::new(e.clone())
        .execute(
            "1",
            json!({ "path": "c.txt", "edits": [{ "oldText": "hello", "newText": "HELLO" }] }),
            None,
            None,
        )
        .await
        .unwrap();

    let on_disk = tokio::fs::read_to_string(dir.path().join("c.txt"))
        .await
        .unwrap();
    // BOM is preserved on write, the edit applied after it.
    assert_eq!(on_disk, "\u{FEFF}HELLO world");
}

#[tokio::test]
async fn edit_errors_on_missing_text() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    WriteTool::new(e.clone())
        .execute(
            "1",
            json!({ "path": "c.txt", "content": "abc" }),
            None,
            None,
        )
        .await
        .unwrap();

    let err = EditTool::new(e)
        .execute(
            "2",
            json!({ "path": "c.txt", "edits": [{ "oldText": "zzz", "newText": "x" }] }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Could not find"));
}

#[tokio::test]
async fn edit_errors_on_ambiguous_text() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    WriteTool::new(e.clone())
        .execute(
            "1",
            json!({ "path": "c.txt", "content": "a a a" }),
            None,
            None,
        )
        .await
        .unwrap();

    let err = EditTool::new(e)
        .execute(
            "2",
            json!({ "path": "c.txt", "edits": [{ "oldText": "a", "newText": "b" }] }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("must be unique"));
}

#[tokio::test]
async fn edit_errors_on_overlapping_occurrences() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    tokio::fs::write(dir.path().join("c.txt"), "aaa")
        .await
        .unwrap();

    let error = EditTool::new(e)
        .execute(
            "1",
            json!({
                "path": "c.txt",
                "edits": [{ "oldText": "aa", "newText": "b" }]
            }),
            None,
            None,
        )
        .await
        .unwrap_err();

    assert!(error.to_string().contains("2 occurrences"));
}

#[tokio::test]
async fn edit_preserves_crlf_line_endings() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    WriteTool::new(e.clone())
        .execute(
            "1",
            json!({ "path": "c.txt", "content": "a\r\nb\r\nc" }),
            None,
            None,
        )
        .await
        .unwrap();

    EditTool::new(e.clone())
        .execute(
            "2",
            json!({ "path": "c.txt", "edits": [{ "oldText": "b", "newText": "B" }] }),
            None,
            None,
        )
        .await
        .unwrap();

    let on_disk = tokio::fs::read_to_string(dir.path().join("c.txt"))
        .await
        .unwrap();
    assert_eq!(on_disk, "a\r\nB\r\nc");
}

#[tokio::test]
async fn edit_preserves_mixed_line_endings_outside_match() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    // First line ending is LF; a later stray CRLF must NOT flip the file to CRLF.
    WriteTool::new(e.clone())
        .execute(
            "1",
            json!({ "path": "c.txt", "content": "a\nb\r\nc\nd" }),
            None,
            None,
        )
        .await
        .unwrap();

    EditTool::new(e.clone())
        .execute(
            "2",
            json!({ "path": "c.txt", "edits": [{ "oldText": "d", "newText": "D" }] }),
            None,
            None,
        )
        .await
        .unwrap();

    let on_disk = tokio::fs::read_to_string(dir.path().join("c.txt"))
        .await
        .unwrap();
    // The unrelated CRLF remains byte-for-byte unchanged.
    assert_eq!(on_disk, "a\nb\r\nc\nD");
}

#[tokio::test]
async fn edit_exact_match_wins_over_fuzzy_ambiguity() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    tokio::fs::write(dir.path().join("c.txt"), "‘one’ and 'one'")
        .await
        .unwrap();

    EditTool::new(e)
        .execute(
            "1",
            json!({
                "path": "c.txt",
                "edits": [{ "oldText": "'one'", "newText": "ONE" }]
            }),
            None,
            None,
        )
        .await
        .unwrap();

    let on_disk = tokio::fs::read_to_string(dir.path().join("c.txt"))
        .await
        .unwrap();
    assert_eq!(on_disk, "‘one’ and ONE");
}

#[tokio::test]
async fn edit_fuzzy_match_preserves_unmatched_bytes() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    let original = concat!(
        "\u{FEFF}title: “Résumé”  \r\n",
        "keep—this\n",
        "target: ‘café’   \r\n",
        "tail:\u{3000}雪  \n",
    );
    tokio::fs::write(dir.path().join("c.txt"), original.as_bytes())
        .await
        .unwrap();

    EditTool::new(e)
        .execute(
            "1",
            json!({
                "path": "c.txt",
                "edits": [{
                    "oldText": "target: 'café'\n",
                    "newText": "target: updated\n"
                }]
            }),
            None,
            None,
        )
        .await
        .unwrap();

    let on_disk = tokio::fs::read(dir.path().join("c.txt")).await.unwrap();
    let expected = concat!(
        "\u{FEFF}title: “Résumé”  \r\n",
        "keep—this\n",
        "target: updated\r\n",
        "tail:\u{3000}雪  \n",
    );
    assert_eq!(on_disk, expected.as_bytes());
}

#[tokio::test]
async fn edit_multiple_matches_use_original_byte_ranges() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    tokio::fs::write(dir.path().join("c.txt"), "α ‘one’\r\nβ two  \n")
        .await
        .unwrap();

    EditTool::new(e)
        .execute(
            "1",
            json!({
                "path": "c.txt",
                "edits": [
                    { "oldText": "'one'", "newText": "ONE" },
                    { "oldText": "two", "newText": "TWO" }
                ]
            }),
            None,
            None,
        )
        .await
        .unwrap();

    let on_disk = tokio::fs::read_to_string(dir.path().join("c.txt"))
        .await
        .unwrap();
    assert_eq!(on_disk, "α ONE\r\nβ TWO  \n");
}

#[tokio::test]
async fn edit_rejects_overlapping_fuzzy_matches() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    tokio::fs::write(dir.path().join("c.txt"), "say ‘café’ now")
        .await
        .unwrap();

    let error = EditTool::new(e)
        .execute(
            "1",
            json!({
                "path": "c.txt",
                "edits": [
                    { "oldText": "'café'", "newText": "tea" },
                    { "oldText": "café", "newText": "coffee" }
                ]
            }),
            None,
            None,
        )
        .await
        .unwrap_err();

    assert!(error.to_string().contains("overlap"));
}

#[tokio::test]
async fn edit_fuzzy_matches_smart_quotes() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    // File uses curly quotes; the model sends straight quotes.
    tokio::fs::write(dir.path().join("c.txt"), "say \u{201C}hi\u{201D} now")
        .await
        .unwrap();

    EditTool::new(e.clone())
        .execute(
            "1",
            json!({ "path": "c.txt", "edits": [{ "oldText": "\"hi\"", "newText": "\"bye\"" }] }),
            None,
            None,
        )
        .await
        .unwrap();

    let on_disk = tokio::fs::read_to_string(dir.path().join("c.txt"))
        .await
        .unwrap();
    assert!(on_disk.contains("bye"));
}

#[tokio::test]
async fn edit_and_write_run_sequentially() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    assert_eq!(
        EditTool::new(e.clone()).execution_mode(),
        Some(ToolExecutionMode::Sequential)
    );
    assert_eq!(
        WriteTool::new(e).execution_mode(),
        Some(ToolExecutionMode::Sequential)
    );
}

#[test]
fn expand_user_path_handles_tilde_and_file_scheme() {
    let home = dirs::home_dir().expect("home dir");
    assert_eq!(crate::expand_user_path("~"), home.to_string_lossy());
    assert_eq!(
        crate::expand_user_path("~/sub/x"),
        home.join("sub/x").to_string_lossy()
    );
    assert_eq!(crate::expand_user_path("file:///tmp/a"), "/tmp/a");
    assert_eq!(crate::expand_user_path("relative/p"), "relative/p");
}

// --- M5b: grep / find / ls ---------------------------------------------------

async fn write_file(e: &Arc<dyn ExecutionEnv>, path: &str, content: &str) {
    WriteTool::new(e.clone())
        .execute("w", json!({ "path": path, "content": content }), None, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn ls_lists_entries() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    write_file(&e, "a.txt", "x").await;
    write_file(&e, "b.txt", "y").await;
    write_file(&e, "sub/c.txt", "z").await;

    let res = LsTool::new(e)
        .execute("1", json!({}), None, None)
        .await
        .unwrap();
    let text = text_of(&res);
    assert!(text.contains("a.txt"));
    assert!(text.contains("b.txt"));
    // Directories carry a trailing slash. Plain names appear without a prefix.
    assert!(text.contains("sub/"));
    assert!(!text.lines().any(|l| l.starts_with("f ")));
}

#[tokio::test]
async fn find_matches_glob() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    write_file(&e, "a.rs", "1").await;
    write_file(&e, "b.rs", "2").await;
    write_file(&e, "sub/c.rs", "3").await;
    write_file(&e, "d.txt", "4").await;

    let res = FindTool::new(e)
        .execute("1", json!({ "pattern": "*.rs" }), None, None)
        .await
        .unwrap();
    let text = text_of(&res);
    assert!(text.contains("a.rs"));
    assert!(text.contains("b.rs"));
    assert!(text.contains("c.rs")); // basename match reaches sub/c.rs
    assert!(!text.contains("d.txt"));
}

#[tokio::test]
async fn find_skips_heavy_dirs_and_dotfiles() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    write_file(&e, "src/lib.rs", "1").await;
    write_file(&e, "target/debug/build.rs", "2").await;
    write_file(&e, ".hidden.rs", "3").await;

    let res = FindTool::new(e)
        .execute("1", json!({ "pattern": "*.rs" }), None, None)
        .await
        .unwrap();
    let text = text_of(&res);
    assert!(text.contains("lib.rs"));
    assert!(!text.contains("build.rs")); // target/ is skipped
    assert!(!text.contains(".hidden.rs"));
}

#[tokio::test]
async fn grep_finds_matches_with_locations() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    write_file(
        &e,
        "code.rs",
        "fn main() {}\n// TODO: fix\nlet x = 1;\n// TODO: also",
    )
    .await;

    let res = GrepTool::new(e)
        .execute("1", json!({ "pattern": "TODO" }), None, None)
        .await
        .unwrap();
    let text = text_of(&res);
    assert!(text.contains("code.rs:2:"));
    assert!(text.contains("code.rs:4:"));
    let hits = text.matches("code.rs:").count();
    assert_eq!(hits, 2);
}

#[tokio::test]
async fn grep_filters_by_glob() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    write_file(&e, "a.rs", "needle here").await;
    write_file(&e, "b.txt", "needle here").await;

    let res = GrepTool::new(e)
        .execute(
            "1",
            json!({ "pattern": "needle", "glob": "*.rs" }),
            None,
            None,
        )
        .await
        .unwrap();
    let text = text_of(&res);
    assert!(text.contains("a.rs:"));
    assert!(!text.contains("b.txt"));
}

#[tokio::test]
async fn grep_shows_context_lines() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    write_file(&e, "f.txt", "one\ntwo\nMATCH\nfour\nfive").await;

    let res = GrepTool::new(e)
        .execute("1", json!({ "pattern": "MATCH", "context": 1 }), None, None)
        .await
        .unwrap();
    let text = text_of(&res);
    assert!(text.contains("f.txt-2-two")); // context before
    assert!(text.contains("f.txt:3:MATCH")); // the match
    assert!(text.contains("f.txt-4-four")); // context after
}

#[tokio::test]
async fn grep_context_windows_overlap_without_panic() {
    // Regression: matches on adjacent lines whose context windows overlap. The
    // previous match's trailing-context window already covered the next match,
    // so the old code formed an inverted slice `lines[ctx_start..i]` with
    // ctx_start > i and panicked ("slice index starts at N but ends at M").
    // Each matched line must render once as a match, the shared context once.
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    write_file(&e, "f.txt", "m1\nm2\nm3\nplain\nm4").await;

    let res = GrepTool::new(e)
        .execute("1", json!({ "pattern": "m", "context": 2 }), None, None)
        .await
        .unwrap();
    let text = text_of(&res);
    assert_eq!(
        text,
        "f.txt:1:m1\nf.txt:2:m2\nf.txt:3:m3\nf.txt-4-plain\nf.txt:5:m4"
    );
}

#[tokio::test]
async fn grep_searches_hidden_files_except_git() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    write_file(&e, ".hidden.txt", "needle in hidden").await;
    write_file(&e, ".git/config", "needle in git").await;

    let res = GrepTool::new(e)
        .execute("1", json!({ "pattern": "needle" }), None, None)
        .await
        .unwrap();
    let text = text_of(&res);
    assert!(text.contains(".hidden.txt"), "should search dotfiles");
    assert!(!text.contains(".git/"), ".git stays skipped");
}

#[tokio::test]
async fn grep_truncates_long_lines() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    let long = format!("needle {}", "x".repeat(2000));
    write_file(&e, "f.txt", &long).await;

    let res = GrepTool::new(e)
        .execute("1", json!({ "pattern": "needle" }), None, None)
        .await
        .unwrap();
    let text = text_of(&res);
    assert!(text.contains("... [truncated]"));
    assert!(text.contains("Some lines truncated"));
}

/// Run `grep` with `args` and return the text of its result.
async fn grep_text(e: &Arc<dyn ExecutionEnv>, args: serde_json::Value) -> String {
    let res = GrepTool::new(e.clone())
        .execute("1", args, None, None)
        .await
        .unwrap();
    text_of(&res)
}

#[tokio::test]
async fn grep_skips_a_binary_file_and_searches_the_text_file_beside_it() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    // Valid UTF-8 with a NUL in its head. Before the filter, `grep` matched
    // in such a file.
    e.write_file(
        std::path::Path::new("blob.bin"),
        b"needle in binary\n\0\0\0needle again\n",
    )
    .await
    .unwrap();
    write_file(&e, "note.txt", "needle in text").await;

    let text = grep_text(&e, json!({ "pattern": "needle" })).await;
    assert_eq!(text, "note.txt:1:needle in text");
}

#[tokio::test]
async fn grep_of_one_binary_file_gives_no_match() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    e.write_file(std::path::Path::new("blob.bin"), b"needle\0needle\n")
        .await
        .unwrap();

    let text = grep_text(&e, json!({ "pattern": "needle", "path": "blob.bin" })).await;
    assert_eq!(text, "No matches found.");
}

#[tokio::test]
async fn grep_searches_a_large_text_file_in_full() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    // About 4.6 MB of text with the one match on its last line.
    let line = "the quick brown fox jumps over the lazy dog\n";
    let lines = 104_000;
    let mut content = line.repeat(lines);
    content.push_str("needle at the end\n");
    assert!(content.len() > 4 * 1024 * 1024);
    write_file(&e, "big.txt", &content).await;

    let text = grep_text(&e, json!({ "pattern": "needle" })).await;
    assert_eq!(text, format!("big.txt:{}:needle at the end", lines + 1));
}

#[tokio::test]
async fn grep_decides_binary_from_the_head_only() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    // A NUL after the first 8 KiB does not make the file binary.
    let mut late_nul = "x".repeat(8 * 1024).into_bytes();
    late_nul.extend_from_slice(b"\n\0\nneedle after the head\n");
    e.write_file(std::path::Path::new("late.txt"), &late_nul)
        .await
        .unwrap();
    // A NUL in the last byte of the head does.
    let mut head_nul = "x".repeat(8 * 1024 - 1).into_bytes();
    head_nul.extend_from_slice(b"\0\nneedle in binary\n");
    e.write_file(std::path::Path::new("head.bin"), &head_nul)
        .await
        .unwrap();

    let text = grep_text(&e, json!({ "pattern": "needle" })).await;
    assert_eq!(text, "late.txt:3:needle after the head");
}

#[tokio::test]
async fn grep_skips_invalid_utf8_with_no_nul() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    // No NUL, so the head test passes. The whole read then fails UTF-8
    // validation, and the file is skipped with no error.
    e.write_file(
        std::path::Path::new("latin1.txt"),
        b"needle caf\xe9\nneedle\n",
    )
    .await
    .unwrap();
    write_file(&e, "utf8.txt", "needle café").await;

    let text = grep_text(&e, json!({ "pattern": "needle" })).await;
    assert_eq!(text, "utf8.txt:1:needle café");
}

#[tokio::test]
async fn read_file_head_stops_at_the_limit() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    e.write_file(std::path::Path::new("f.bin"), b"0123456789")
        .await
        .unwrap();
    let path = std::path::Path::new("f.bin");

    assert_eq!(e.read_file_head(path, 4).await.unwrap(), b"0123");
    assert_eq!(e.read_file_head(path, 10).await.unwrap(), b"0123456789");
    assert_eq!(e.read_file_head(path, 64).await.unwrap(), b"0123456789");
    assert_eq!(e.read_file_head(path, 0).await.unwrap(), b"");
    let missing = e
        .read_file_head(std::path::Path::new("none.bin"), 4)
        .await
        .unwrap_err();
    assert_eq!(missing.kind, crate::EnvErrorKind::NotFound);
}

use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// One request to the question reporter.
#[derive(Clone, Debug)]
struct RecordedRequest {
    method: String,
    path: String,
    body: String,
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Read an HTTP/1.1 request head (up to `\r\n\r\n`) plus a `Content-Length` body.
async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<RecordedRequest> {
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 1024];
    // Read until the header terminator is seen (or the peer closes).
    let header_end = loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break buf.len();
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end.min(buf.len())]).into_owned();
    let mut header_lines = head.lines();
    let request_line = header_lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    let content_length = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            if k.trim().eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    // Body bytes already buffered past the header, plus any remainder.
    let mut body: Vec<u8> = buf[header_end.min(buf.len())..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    Some(RecordedRequest {
        method,
        path,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

// === ask_user daemon reporting ================================================
//
// `AskUserTool` best-effort reports every pending ask to the daemon's
// attention queue (`POST /agent/ask/report` on `register`, `POST
// /agent/ask/clear` once it resolves) via fire-and-forget `tokio::spawn`
// tasks. The fixture records both requests on the same loopback endpoint.

use crate::ask_user::{AskAnswer, AskBroker, AskOutcome, AskUserTool};
use serde_json::Value;
use std::time::Duration;

/// Records each request to the question reporter in arrival order.
struct MultiMockDaemon {
    url: String,
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
}

async fn spawn_multi_mock_daemon(
    status_line: &'static str,
    resp_body: &'static str,
) -> MultiMockDaemon {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_task = recorded.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            if let Some(req) = read_http_request(&mut stream).await {
                recorded_task.lock().unwrap().push(req);
            }
            let response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.flush().await;
        }
    });
    MultiMockDaemon {
        url: format!("http://{addr}"),
        recorded,
    }
}

/// Poll `recorded` until it holds at least `n` requests or `timeout` elapses,
/// then return a snapshot. Bounded and deterministic: no fixed sleep, and no
/// unbounded wait if the fire-and-forget tasks never land (a daemon-down test
/// wants exactly that outcome).
async fn wait_for_recorded(
    recorded: &Arc<Mutex<Vec<RecordedRequest>>>,
    n: usize,
    timeout: Duration,
) -> Vec<RecordedRequest> {
    let start = std::time::Instant::now();
    loop {
        {
            let guard = recorded.lock().unwrap();
            if guard.len() >= n {
                return guard.clone();
            }
        }
        if start.elapsed() > timeout {
            return recorded.lock().unwrap().clone();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn one_confirm(danger: bool, confirm_token: Option<&str>) -> Value {
    let mut q = json!({
        "id": "go",
        "kind": "confirm",
        "prompt": "Proceed?",
        "danger": danger,
    });
    if let Some(tok) = confirm_token {
        q["confirm_token"] = json!(tok);
    }
    json!({ "questions": [q] })
}

fn one_text() -> Value {
    json!({ "questions": [{ "id": "name", "kind": "text", "prompt": "What's the filename?" }] })
}

/// Drive `tool.execute` to completion, resolving the pending ask with
/// `outcome` as soon as it registers. Mirrors the resolver pattern used by the
/// broker tests in `ask_user.rs`.
async fn run_and_resolve(
    tool: &AskUserTool,
    broker: &Arc<AskBroker>,
    tool_call_id: &'static str,
    args: Value,
    outcome: AskOutcome,
) -> AgentToolResult {
    let fut = tool.execute(tool_call_id, args, None, None);
    let resolver = async {
        while !broker.has_pending(tool_call_id) {
            tokio::task::yield_now().await;
        }
        broker.resolve(tool_call_id, outcome);
    };
    let (res, ()) = tokio::join!(fut, resolver);
    res.expect("ask resolves")
}

#[tokio::test]
async fn ask_report_flags_danger_confirm_as_approval() {
    let mock = spawn_multi_mock_daemon("200 OK", r#"{"ok":true}"#).await;
    let dir = tempdir().unwrap();
    let broker = Arc::new(AskBroker::new());
    broker.attach();
    let tool = AskUserTool::local(broker.clone(), env(dir.path()))
        .with_events(format!("{}/observe", mock.url));

    run_and_resolve(
        &tool,
        &broker,
        "c1",
        one_confirm(true, None),
        AskOutcome::Dismissed,
    )
    .await;

    let recs = wait_for_recorded(&mock.recorded, 2, Duration::from_millis(1500)).await;
    assert_eq!(recs.len(), 2, "expected a report and a clear: {recs:?}");
    let report = recs
        .iter()
        .find(|r| r.path == "/observe" && r.body.contains(r#""event":"raised""#))
        .expect("report sent");
    let raised: Value = serde_json::from_str(&recs[0].body).unwrap();
    let closed: Value = serde_json::from_str(&recs[1].body).unwrap();
    assert_eq!(raised["event"], "raised");
    assert_eq!(closed["event"], "closed");
    assert_eq!(raised["observer"], closed["observer"]);
    assert_eq!(raised["cwd"], dir.path().to_str().unwrap());
    assert_eq!(report.method, "POST");
    assert!(
        report.body.contains("\"kind\":\"approval\""),
        "{}",
        report.body
    );
    assert!(
        report.body.contains("\"tool_call_id\":\"c1\""),
        "{}",
        report.body
    );
    assert!(report.body.contains("\"observer\":"), "{}", report.body);
    let clear = recs
        .iter()
        .find(|r| r.path == "/observe" && r.body.contains(r#""event":"closed""#))
        .expect("clear sent");
    assert!(
        clear.body.contains("\"tool_call_id\":\"c1\""),
        "{}",
        clear.body
    );
}

#[tokio::test]
async fn ask_report_flags_confirm_token_as_approval() {
    let mock = spawn_multi_mock_daemon("200 OK", r#"{"ok":true}"#).await;
    let dir = tempdir().unwrap();
    let broker = Arc::new(AskBroker::new());
    broker.attach();
    let tool = AskUserTool::local(broker.clone(), env(dir.path()))
        .with_events(format!("{}/observe", mock.url));

    run_and_resolve(
        &tool,
        &broker,
        "c1",
        one_confirm(false, Some("DELETE")),
        AskOutcome::Dismissed,
    )
    .await;

    let recs = wait_for_recorded(&mock.recorded, 1, Duration::from_millis(1500)).await;
    let report = recs
        .iter()
        .find(|r| r.path == "/observe" && r.body.contains(r#""event":"raised""#))
        .expect("report sent");
    assert!(
        report.body.contains("\"kind\":\"approval\""),
        "{}",
        report.body
    );
}

#[tokio::test]
async fn ask_report_plain_question_is_input() {
    let mock = spawn_multi_mock_daemon("200 OK", r#"{"ok":true}"#).await;
    let dir = tempdir().unwrap();
    let broker = Arc::new(AskBroker::new());
    broker.attach();
    let tool = AskUserTool::local(broker.clone(), env(dir.path()))
        .with_events(format!("{}/observe", mock.url));

    run_and_resolve(
        &tool,
        &broker,
        "c1",
        one_text(),
        AskOutcome::Answered(vec![AskAnswer {
            id: "name".into(),
            value: json!("out.csv"),
            label: None,
            freeform: Some("out.csv".into()),
        }]),
    )
    .await;

    let recs = wait_for_recorded(&mock.recorded, 2, Duration::from_millis(1500)).await;
    let report = recs
        .iter()
        .find(|r| r.path == "/observe" && r.body.contains(r#""event":"raised""#))
        .expect("report sent");
    assert!(
        report.body.contains("\"kind\":\"input\""),
        "{}",
        report.body
    );
    // The clear fires after an answered outcome too.
    assert!(
        recs.iter()
            .any(|r| r.path == "/observe" && r.body.contains(r#""event":"closed""#)),
        "expected a clear after answering: {recs:?}"
    );
}

#[tokio::test]
async fn ask_clear_fires_after_dismiss() {
    let mock = spawn_multi_mock_daemon("200 OK", r#"{"ok":true}"#).await;
    let dir = tempdir().unwrap();
    let broker = Arc::new(AskBroker::new());
    broker.attach();
    let tool = AskUserTool::local(broker.clone(), env(dir.path()))
        .with_events(format!("{}/observe", mock.url));

    run_and_resolve(&tool, &broker, "c1", one_text(), AskOutcome::Dismissed).await;

    let recs = wait_for_recorded(&mock.recorded, 2, Duration::from_millis(1500)).await;
    assert!(
        recs.iter()
            .any(|r| r.path == "/observe" && r.body.contains(r#""event":"closed""#)),
        "expected a clear after dismissal: {recs:?}"
    );
}

#[tokio::test]
async fn ask_headless_auto_resolve_does_not_report() {
    let mock = spawn_multi_mock_daemon("200 OK", r#"{"ok":true}"#).await;
    let dir = tempdir().unwrap();
    // No `broker.attach()` — the headless auto-resolve path never registers,
    // so it must never report either (nothing was ever pending for a human).
    let broker = Arc::new(AskBroker::new());
    let tool =
        AskUserTool::local(broker, env(dir.path())).with_events(format!("{}/observe", mock.url));

    let res = tool.execute("c1", one_text(), None, None).await.unwrap();
    assert_eq!(res.details["questions"][0]["answered_by"], json!("auto"));

    // Give any stray fire-and-forget task a bounded chance to land, then
    // assert nothing did.
    let recs = wait_for_recorded(&mock.recorded, 1, Duration::from_millis(300)).await;
    assert!(
        recs.is_empty(),
        "headless auto-resolve must not report: {recs:?}"
    );
}

#[tokio::test]
async fn ask_daemon_down_does_not_delay_resolution() {
    // Bind then immediately drop the listener so the port refuses connections
    // (mirrors `research_daemon_unreachable_is_clean_error` above).
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);

    let dir = tempdir().unwrap();
    let broker = Arc::new(AskBroker::new());
    broker.attach();
    let tool = AskUserTool::local(broker.clone(), env(dir.path()))
        .with_events(format!("http://{addr}/observe"));

    let start = std::time::Instant::now();
    let res = run_and_resolve(
        &tool,
        &broker,
        "c1",
        one_text(),
        AskOutcome::Answered(vec![AskAnswer {
            id: "name".into(),
            value: json!("out.csv"),
            label: None,
            freeform: Some("out.csv".into()),
        }]),
    )
    .await;

    assert!(res.details["questions"][0]["value"] == json!("out.csv"));
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "a down daemon must not delay the ask: {:?}",
        start.elapsed()
    );
}
