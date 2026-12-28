//! Auto-save: edited files save when typing pauses and when the window loses focus; a file changed
//! on disk keeps its version.

use std::fs;

use gpui_kit::{ClipboardItem, test::TestWindowExt as _};

use crate::check::Check;

pub fn run(check: &mut Check) {
    saves_after_focus_loss(check);
    saves_once_typing_pauses(check);
    saves_as_subwy_quits(check);
    pasted_returns_save_as_the_files_line_ending(check);
    mixed_line_endings_convert_to_lf(check);
    pastes_over_occurrences(check);
}

fn pastes_over_occurrences(check: &mut Check) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("note.md");
    fs::write(&file, "word end\n").unwrap();
    let window = check.open(Some(dir.path()));
    check
        .cx
        .write_to_clipboard(ClipboardItem::new_string("one\r\ntwo".into()));
    check.keys(window, "down down enter right ctrl-g cmd-v cmd-s");
    let saved = check.wait_until(|_| fs::read(&file).is_ok_and(|bytes| bytes == b"one\ntwo end\n"));
    check.expect_eq("Ctrl+G paste keeps LF endings", saved, true);
    check.keys(window, "cmd-a");
    check.cx.simulate_input(window, "word word");
    check.keys(window, "cmd-up right ctrl-g ctrl-g cmd-v");
    let text = check.workspace(window, |w, cx| w.active_text(cx));
    check.expect_eq(
        "Ctrl+G distributes CRLF lines",
        text.as_deref(),
        Some("one two"),
    );
    check.keys(window, "cmd-z");
    let text = check.workspace(window, |w, cx| w.active_text(cx));
    check.expect_eq(
        "one undo restores both words",
        text.as_deref(),
        Some("word word"),
    );
    check.cx.simulate_input(window, "x");
    let text = check.workspace(window, |w, cx| w.active_text(cx));
    check.expect_eq(
        "undo restores separate selections",
        text.as_deref(),
        Some("x x"),
    );
    check.keys(window, "cmd-a");
    check.cx.simulate_input(window, "word word");
    check
        .cx
        .write_to_clipboard(ClipboardItem::new_string("one\r\ntwo\r\n".into()));
    check.keys(window, "cmd-up right ctrl-g ctrl-g cmd-v");
    let text = check.workspace(window, |w, cx| w.active_text(cx));
    check.expect_eq(
        "a final CRLF terminates the second line",
        text.as_deref(),
        Some("one two"),
    );
    // Compare with native LF paste: moving down can add a cursor for each match.
    let mut paste_below = |clipboard: &str| {
        check
            .cx
            .write_to_clipboard(ClipboardItem::new_string(clipboard.into()));
        check.keys(window, "cmd-a");
        check.cx.simulate_input(window, "word word\nxxxx");
        check.keys(window, "cmd-up right ctrl-g ctrl-g cmd-alt-down cmd-v");
        check.workspace(window, |w, cx| w.active_text(cx)).unwrap()
    };
    let native = paste_below("one\ntwo");
    let normalized = paste_below("one\r\ntwo");
    check.expect_eq(
        "paste reaches additional cursors",
        native.matches("one\ntwo").count() > 2,
        true,
    );
    check.expect_eq(
        "added cursors receive the same paste for CRLF",
        normalized,
        native,
    );
}

/// Typing that stops for a moment is saved, so a crash loses at most that moment.
fn saves_once_typing_pauses(check: &mut Check) {
    let dir = tempfile::tempdir().expect("temp dir");
    let a = dir.path().join("a.md");
    fs::write(&a, "alpha\n").expect("write");
    let window = check.open(Some(dir.path()));
    // Rows: the folder, a.md.
    check.keys(window, "down down enter");
    check.cx.simulate_input(window, "z");
    let typing = fs::read_to_string(&a).ok();
    check.expect_eq(
        "a file is not saved while typing goes on",
        typing,
        Some("alpha\n".to_string()),
    );
    check.cx.advance_clock(std::time::Duration::from_secs(3));
    let saved = check.wait_until(|_| fs::read_to_string(&a).is_ok_and(|text| text == "zalpha\n"));
    check.expect_eq("an edited file saves once typing pauses", saved, true);
}

fn saves_after_focus_loss(check: &mut Check) {
    let dir = tempfile::tempdir().expect("temp dir");
    let (a, b) = (dir.path().join("a.md"), dir.path().join("b.md"));
    fs::write(&a, "alpha\n").expect("write");
    fs::write(&b, "beta\n").expect("write");
    let window = check.open(Some(dir.path()));

    check.keys(window, "down down enter");
    check.cx.simulate_input(window, "x");
    // What the window does when it loses focus.
    check.update_workspace(window, |w, window, cx| w.save_edited(window, cx));
    let saved = check.wait_until(|_| fs::read_to_string(&a).is_ok_and(|text| text == "xalpha\n"));
    check.expect_eq(
        "an edited file saves when the window loses focus",
        saved,
        true,
    );

    check.keys(window, "cmd-1 down enter");
    check.cx.simulate_input(window, "y");
    fs::write(&b, "changed\n").expect("write");
    check.update_workspace(window, |w, window, cx| w.save_edited(window, cx));
    for _ in 0..10 {
        check.cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    check.expect_eq(
        "a file changed on disk is not overwritten",
        fs::read_to_string(&b).ok(),
        Some("changed\n".to_string()),
    );
    let text = check.workspace(window, |w, cx| w.active_text(cx));
    check.expect_eq(
        "its edits stay in the tab",
        text,
        Some("ybeta\n".to_string()),
    );
}

/// Quit from outside (the Dock, a script) skips the Quit key's saving; the quit handler writes the
/// edits before subwy is gone.
fn saves_as_subwy_quits(check: &mut Check) {
    let dir = tempfile::tempdir().expect("temp dir");
    let a = dir.path().join("a.md");
    fs::write(&a, "alpha\n").expect("write");
    let window = check.open(Some(dir.path()));

    // Rows: the folder, a.md.
    check.keys(window, "down down enter");
    check.cx.simulate_input(window, "q");
    // What the quit handler does.
    check.update_workspace(window, |w, _, cx| w.save_edited_now(cx));
    check.expect_eq(
        "an edited file is written as subwy quits",
        fs::read_to_string(&a).ok(),
        Some("qalpha\n".to_string()),
    );
}

/// Text copied from elsewhere may break its lines with `\r\n` or `\r`; pasted, it saves with the
/// file's own line ending, so the file never turns mixed (and read-only).
fn pasted_returns_save_as_the_files_line_ending(check: &mut Check) {
    let dir = tempfile::tempdir().expect("temp dir");
    let (crlf, lf) = (dir.path().join("crlf.txt"), dir.path().join("lf.txt"));
    fs::write(&crlf, "end\r\n").expect("write");
    fs::write(&lf, "end\n").expect("write");
    let window = check.open(Some(dir.path()));
    check
        .cx
        .write_to_clipboard(ClipboardItem::new_string("one\r\ntwo\rthree\n".to_string()));

    check.keys(window, "down down enter cmd-v");
    check.update_workspace(window, |w, window, cx| w.save_edited(window, cx));
    let saved = check.wait_until(|_| {
        fs::read(&crlf).is_ok_and(|bytes| bytes == b"one\r\ntwo\r\nthree\r\nend\r\n")
    });
    check.expect_eq("a paste saves with a CRLF file's line ending", saved, true);

    check.keys(window, "cmd-1 down enter cmd-v");
    check.update_workspace(window, |w, window, cx| w.save_edited(window, cx));
    let saved =
        check.wait_until(|_| fs::read(&lf).is_ok_and(|bytes| bytes == b"one\ntwo\nthree\nend\n"));
    check.expect_eq("a paste saves with an LF file's line ending", saved, true);
}

/// A file with both `\n` and `\r\n` opens read-only under a banner; its button writes the file with
/// `\n` alone and typing works again.
fn mixed_line_endings_convert_to_lf(check: &mut Check) {
    let dir = tempfile::tempdir().expect("temp dir");
    let a = dir.path().join("a.md");
    fs::write(&a, "one\ntwo\r\nthree\n").expect("write");
    let window = check.open(Some(dir.path()));

    // Rows: the folder, a.md.
    check.keys(window, "down down enter");
    check.cx.simulate_input(window, "x");
    let text = check.workspace(window, |w, cx| w.active_text(cx));
    check.expect_eq(
        "a file with mixed line endings takes no typing",
        text,
        Some("one\ntwo\nthree\n".to_string()),
    );
    check.shot(window, "saving-1-mixed-line-endings");

    // From the tree: the button also brings the keyboard back to the editor.
    check.keys(window, "cmd-1");
    check
        .cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("convert-to-lf", cx);
        })
        .expect("window");
    let saved = check.wait_until(|_| fs::read(&a).is_ok_and(|bytes| bytes == b"one\ntwo\nthree\n"));
    check.expect_eq("converting writes the file with LF alone", saved, true);
    check.cx.simulate_input(window, "x");
    let text = check.workspace(window, |w, cx| w.active_text(cx));
    check.expect_eq(
        "a converted file takes typing",
        text,
        Some("xone\ntwo\nthree\n".to_string()),
    );
    check.shot(window, "saving-2-converted-to-lf");
}
