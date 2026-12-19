//! Exercise the review, cancellation and explicit commit on the GPUI test platform.

use super::*;

#[gpui::test]
fn bulk_import_requires_confirmation_and_skips_duplicates(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "bulk-import");
    std::fs::create_dir_all(&h.dir).expect("directory");
    let path = h.dir.join("profiles.csv");
    std::fs::write(&path, "host\none.example.test\nONE.example.test\nbad host\n").expect("fixture");
    cx.run_until_parked();
    let review = |cx: &mut VisualTestContext| {
        click_inside(cx, "bulk-import-button");
        let input = h.root.read_with(cx, |r, _| match &r.dialog {
            Some(Dialog::BulkImport(dialog)) => dialog.path.clone(),
            _ => panic!("missing dialog"),
        });
        input.update(cx, |field, cx| field.set_text(path.display().to_string(), cx));
        click_inside(cx, "bulk-preview");
        wait_until(cx, "validated preview", |cx| {
            h.root.read_with(cx, |r, _| matches!(&r.dialog, Some(Dialog::BulkImport(dialog))
                if dialog.preview.as_ref().is_some_and(|p| p.ready() == 1 && p.duplicates() == 1 && p.rows().len() == 3)))
        });
    };
    review(cx);
    click_inside(cx, "bulk-cancel");
    assert!(
        h.runtime
            .block_on(h.services.load())
            .expect("no writes")
            .profiles
            .is_empty()
    );
    review(cx);
    click_inside(cx, "bulk-confirm");
    wait_until(cx, "new profile", |cx| {
        h.state.read_with(cx, |s, _| s.catalog.profiles.len() == 1)
    });
    assert!(h.root.read_with(cx, |r, _| r.dialog.is_none()));
    assert!(h.services.sessions().is_empty());
    h.shutdown();
}
