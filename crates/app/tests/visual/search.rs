//! Find in the editor (Cmd+F) and folder (Cmd+Shift+F).

use std::{path::PathBuf, time::Duration};

use gpui_kit::{
    component::{Theme, ThemeMode},
    test::TestWindowExt as _,
    *,
};

use crate::check::{Check, fixture};

/// The center of the panel's list row `row` at 100% zoom, in a 1280-wide window: below the title
/// bar (38), the gap (8), the border (1), the sign (58) and the query's field with the room around
/// it (54); rows are 30 high.
fn row_center(row: usize) -> Point<Pixels> {
    point(
        px(640.),
        px(38. + 8. + 1. + 58. + 54. + 30. * row as f32 + 15.),
    )
}

/// Opens the search from the tree, types `query` a key at a time and waits out the pause before
/// it searches. From the tree: in the editor, gpui-kit binds Cmd+Shift+F to its own replace bar.
fn find(check: &mut Check, window: AnyWindowHandle, query: &str) {
    check.keys(window, "cmd-shift-f");
    let keys: Vec<String> = query
        .chars()
        .map(|c| match c {
            ' ' => "space".to_string(),
            c if c.is_uppercase() => format!("shift-{}", c.to_lowercase()),
            c => c.to_string(),
        })
        .collect();
    check.keys(window, &keys.join(" "));
    check.cx.advance_clock(Duration::from_millis(200));
    check.cx.run_until_parked();
}

/// Checks the active file and its cursor line as Cmd+Alt+Shift+C copies them (`path:line`,
/// one-based), then gives the tree the keys for the next search.
fn expect_reference(check: &mut Check, window: AnyWindowHandle, what: &str, want: &str) {
    check.keys(window, "cmd-alt-shift-c");
    let copied = check.clipboard();
    check.expect_eq(what, copied.as_deref(), Some(want));
    check.keys(window, "cmd-1");
}

/// Alt+F7 lists the lines that link to the active file; Enter opens one at its line.
fn backlinks(check: &mut Check) {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("a.md"), "intro\nsee [b](b.md)\n").expect("write");
    std::fs::write(dir.path().join("b.md"), "# B\n").expect("write");
    let window = check.open(Some(dir.path()));
    check.keys(window, "down down down enter alt-f7");
    check.wait_until(|check| {
        check
            .workspace(window, |w, cx| w.search_summary(cx))
            .is_some()
    });
    let summary = check.workspace(window, |w, cx| w.search_summary(cx));
    check.expect_eq(
        "alt-f7 finds the link to the file",
        summary.as_deref(),
        Some("1 match in 1 file"),
    );
    check.keys(window, "enter");
    expect_reference(check, window, "enter opens the linking line", "a.md:2");
}

fn editor_find(check: &mut Check) {
    use gpui_kit::component::input::{EditorState, InputEvent, InputState};
    let editor = std::rc::Rc::new(std::cell::RefCell::new(None));
    let _editor_observer = check.cx.update(|cx| {
        let editor = editor.clone();
        cx.observe_new::<EditorState>(move |_, _, cx| *editor.borrow_mut() = Some(cx.weak_entity()))
    });
    let inputs = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let _observer = check.cx.update(|cx| {
        let inputs = inputs.clone();
        cx.observe_new::<InputState>(move |_, _, cx| inputs.borrow_mut().push(cx.weak_entity()))
    });
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("example"), "leaf 준영\n").expect("write");
    let window = check.open(Some(dir.path()));
    check.keys(window, "down down enter cmd-f");
    // Draw between characters so the search panel sees each change to the viewport anchor.
    for key in ["l", "e", "a", "f"] {
        check
            .cx
            .update_window(window, |_, window, cx| window.render_frame(cx))
            .expect("window");
        check.keys(window, key);
    }
    let editor = editor.borrow().as_ref().unwrap().upgrade().unwrap();
    let query = check
        .cx
        .update(|cx| editor.read(cx).search_session().query.clone());
    check.expect_eq("Find keeps consecutive keystrokes", query.as_str(), "leaf");
    check.keys(window, "cmd-a backspace escape cmd-f");
    let field = check
        .cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            inputs
                .borrow()
                .iter()
                .filter_map(|input| input.upgrade())
                .find(|input| input.focus_handle(cx).is_focused(window))
                .expect("focused Find field")
        })
        .unwrap();
    // macOS can start the next syllable before the frame for the committed one.
    let next = check.cx.update(|cx| {
        cx.subscribe(&field, move |field, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) && field.read(cx).value() == "준" {
                cx.update_window(window, |_, window, cx| {
                    field.update(cx, |input, cx| {
                        input.replace_and_mark_text_in_range(None, "ㅇ", Some(1..1), window, cx)
                    });
                })
                .unwrap();
            }
        })
    });
    check
        .cx
        .update_window(window, |_, window, cx| {
            field.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "준", Some(1..1), window, cx);
                input.replace_text_in_range(None, "준", window, cx);
            });
        })
        .unwrap();
    drop(next);
    check
        .cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            field.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "영", Some(1..1), window, cx);
                input.replace_text_in_range(None, "영", window, cx);
            });
        })
        .unwrap();
    let query = check.cx.update(|cx| field.read(cx).value().to_string());
    check.expect_eq(
        "Find keeps consecutive IME syllables",
        query.as_str(),
        "준영",
    );
    let result = check.cx.update(|cx| {
        let search = editor.read(cx).search_session();
        (search.query.clone(), search.matcher.len())
    });
    check.expect_eq(
        "Find matches the full query",
        result,
        ("준영".to_string(), 1),
    );
    check.keys(window, "escape cmd-w");
}

pub fn run(check: &mut Check) {
    editor_find(check);
    backlinks(check);
    let fixture = fixture();
    let window = check.open(Some(fixture.path()));

    // "leaf" is on four lines of three files (gitignored target/ left out): paths.md line 3,
    // README.md line 1, main.rs lines 3 and 6. Enter opens the first, the cursor on its line.
    find(check, window, "leaf");
    check.shot(window, "search-results");
    // Under the list, the selected match's file with the match selected.
    let previewed = |check: &mut Check| check.workspace(window, |w, cx| w.search_preview(cx));
    let first = Some(("docs/guide/paths.md".to_string(), "leaf".to_string()));
    let shown = check.wait_until(|check| previewed(check) == first);
    check.expect_eq("the preview shows the first match", shown, true);
    check.keys(window, "down down");
    let later = Some(("src/main.rs".to_string(), "leaf".to_string()));
    let shown = check.wait_until(|check| previewed(check) == later);
    check.shot(window, "search-preview");
    check.expect_eq("the preview follows the selection", shown, true);
    check.keys(window, "up up enter");
    let active = check.workspace(window, |w, cx| w.active_file(cx));
    check.expect_eq(
        "enter opens the first match's file",
        active,
        Some(PathBuf::from("docs/guide/paths.md")),
    );
    expect_reference(
        check,
        window,
        "the cursor is on the first match's line",
        "docs/guide/paths.md:3",
    );

    // Down steps to the next match and stops at the last; Up goes back.
    find(check, window, "leaf");
    check.keys(window, "down down down down enter");
    expect_reference(
        check,
        window,
        "down stops at the last match",
        "src/main.rs:6",
    );
    find(check, window, "leaf");
    check.keys(window, "down down down up enter");
    expect_reference(check, window, "up goes back a line", "src/main.rs:3");

    // Smart case: lower case finds "paths" first, an upper-case letter only "Path".
    find(check, window, "path");
    check.keys(window, "enter");
    expect_reference(
        check,
        window,
        "a lower-case query ignores case",
        "docs/guide/paths.md:1",
    );
    find(check, window, "Path");
    check.keys(window, "down enter");
    expect_reference(
        check,
        window,
        "an upper-case letter makes case matter",
        "src/main.rs:5",
    );

    // A file already open moves its cursor to the line.
    find(check, window, "absolute");
    check.keys(window, "enter");
    expect_reference(
        check,
        window,
        "an open file moves its cursor to the match",
        "docs/guide/paths.md:8",
    );

    // A click on a line opens it: README.md's, the second.
    find(check, window, "leaf");
    check
        .cx
        .simulate_click(window, row_center(1), Modifiers::default());
    expect_reference(
        check,
        window,
        "a click opens the clicked line",
        "README.md:1",
    );

    // No match: Enter opens nothing; Escape closes and gives the keys back to the tree.
    find(check, window, "zzz");
    check.shot(window, "search-no-matches");
    check.keys(window, "enter");
    let active = check.workspace(window, |w, cx| w.active_file(cx));
    check.expect_eq(
        "enter with no match opens nothing",
        active,
        Some(PathBuf::from("README.md")),
    );
    check.keys(window, "escape up");
    let selected = check.workspace(window, |w, cx| w.tree_selection(cx));
    check.expect_eq(
        "escape gives focus back to the tree",
        selected,
        Some(PathBuf::from(".gitignore")),
    );

    // Cmd+Shift+F closes it again and the tree keeps walking.
    find(check, window, "leaf");
    check.keys(window, "cmd-shift-f down");
    let selected = check.workspace(window, |w, cx| w.tree_selection(cx));
    check.expect_eq(
        "cmd-shift-f gives focus back to the tree",
        selected,
        Some(PathBuf::from("README.md")),
    );

    long_list(check);
    in_folder(check);

    // On light paper and zoomed: every size scales.
    let was = check.cx.update(|cx| Theme::global(cx).mode);
    check
        .cx
        .update(|cx| Theme::change(ThemeMode::Light, None, cx));
    check.keys(window, "cmd-=");
    find(check, window, "the");
    check.shot(window, "search-light-zoomed");
    check.keys(window, "escape cmd-0");
    check.cx.update(|cx| Theme::change(was, None, cx));
}

/// Cmd+Shift+F on a folder in the tree searches that folder only (IntelliJ's Directory scope).
fn in_folder(check: &mut Check) {
    let fixture = fixture();
    let window = check.open(Some(fixture.path()));
    // Rows: the folder, docs. "leaf" is in docs/guide/paths.md, README.md and src/main.rs.
    check.keys(window, "down down");
    find(check, window, "leaf");
    check.shot(window, "search-in-folder");
    check.keys(window, "down down down enter");
    expect_reference(
        check,
        window,
        "a folder's search finds only what it holds",
        "docs/guide/paths.md:3",
    );
}

/// More matches than fit: the list scrolls to keep the selected line in view.
fn long_list(check: &mut Check) {
    let dir = tempfile::tempdir().expect("temp dir");
    let text: String = (1..=40).map(|i| format!("item {i}\n")).collect();
    std::fs::write(dir.path().join("many.md"), text).expect("write");
    let window = check.open(Some(dir.path()));
    find(check, window, "item");
    check.keys(window, &["down"; 20].join(" "));
    check.shot(window, "search-scrolled");
    check.keys(window, "enter");
    expect_reference(
        check,
        window,
        "down walks past the shown rows",
        "many.md:21",
    );
}
