//! Text in Formular-XObjects bearbeiten: auflösen → bearbeiten → speichern → neu laden.

use pdftool_core::{Document, ParaFrame, Paragraph, TextBlock};

fn fixture(name: &str) -> Document {
    let path = format!("{}/../../tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    Document::open(path).unwrap()
}

fn reload(doc: &Document) -> Document {
    Document::from_bytes(doc.to_bytes().unwrap()).unwrap()
}

fn texts(doc: &Document, page: usize) -> Vec<String> {
    let blocks = doc.text_blocks(page).unwrap();
    blocks.into_iter().map(|b| b.text).collect()
}

fn block(doc: &Document, page: usize, text: &str) -> TextBlock {
    let blocks = doc.text_blocks(page).unwrap();
    let found = blocks.iter().find(|b| b.text == text).cloned();
    found.unwrap_or_else(|| panic!("kein Block {text:?}: {blocks:#?}"))
}

fn paragraph(doc: &Document, page: usize, text: &str) -> Paragraph {
    let paras = doc.paragraphs(page).unwrap();
    let found = paras.iter().find(|p| p.text == text).cloned();
    found.unwrap_or_else(|| panic!("kein Absatz {text:?}: {paras:#?}"))
}

fn frame(p: &Paragraph) -> ParaFrame {
    ParaFrame {
        origin: p.origin,
        width: None,
        justify: false,
    }
}

const FORM_TEXTS: [&str; 3] = ["Rechnung Nummer 4711", "Gesamtpreis", "Verschachtelt"];

#[test]
fn finds_text_at_its_place() {
    let doc = fixture("form_text.pdf");
    assert_eq!(texts(&doc, 0), FORM_TEXTS);
    let b = block(&doc, 0, "Rechnung Nummer 4711");
    assert!((b.origin.x - 72.0).abs() < 0.01 && (b.origin.y - 700.0).abs() < 0.01);
    // Das innere Formular ist auf die Hälfte verkleinert.
    let b = block(&doc, 0, "Verschachtelt");
    assert!((b.origin.x - 72.0).abs() < 0.01 && (b.origin.y - 500.0).abs() < 0.01);
    assert!((b.size_on_page - 10.0).abs() < 0.01);
    // Seite 2 verschiebt dasselbe Formular um 100 pt nach unten.
    let b = block(&doc, 1, "Rechnung Nummer 4711");
    assert!((b.origin.y - 600.0).abs() < 0.01);
    // Das Bild im Formular ist jetzt einzeln wählbar.
    assert_eq!(doc.page_images(0).unwrap().len(), 1);
}

#[test]
fn reading_changes_nothing() {
    let doc = fixture("form_text.pdf");
    let before = doc.to_bytes().unwrap();
    doc.paragraphs(0).unwrap();
    doc.page_images(0).unwrap();
    assert_eq!(doc.to_bytes().unwrap().len(), before.len());
}

#[test]
fn edit_saves_and_leaves_other_pages_alone() {
    let mut doc = fixture("form_text.pdf");
    let b = block(&doc, 0, "Rechnung Nummer 4711");
    doc.edit_text_block(0, &b, "Rechnung Nummer 1147").unwrap();
    let saved = reload(&doc);
    let expected = ["Rechnung Nummer 1147", "Gesamtpreis", "Verschachtelt"];
    assert_eq!(texts(&saved, 0), expected);
    // Seite 2 benutzt dasselbe Formular und bleibt, wie sie war.
    assert_eq!(texts(&saved, 1)[1..], FORM_TEXTS);
    assert_eq!(saved.page_images(0).unwrap().len(), 1);

    assert!(doc.undo().unwrap());
    assert_eq!(texts(&reload(&doc), 0), FORM_TEXTS);
}

#[test]
fn same_font_name_means_different_fonts() {
    let mut doc = fixture("form_text.pdf");
    let own = block(&doc, 1, "Eigener Text");
    let form = block(&doc, 1, "Gesamtpreis");
    assert_ne!(own.font, form.font);
    let p = paragraph(&doc, 1, "Gesamtpreis");
    doc.set_paragraph(1, &p, "Gesamtsumme", frame(&p)).unwrap();
    let saved = reload(&doc);
    let own = block(&saved, 1, "Eigener Text");
    let form = block(&saved, 1, "Gesamtsumme");
    assert_eq!(saved.font_display_name(1, &own.font), "Courier");
    assert_eq!(saved.font_display_name(1, &form.font), "Helvetica");
}

#[test]
fn edit_undo_redo_across_saves() {
    let dir = std::env::temp_dir().join(format!("pdftool-form-text-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.pdf");
    let mut doc = fixture("form_text.pdf");
    let p = paragraph(&doc, 1, "Gesamtpreis");
    doc.set_paragraph(1, &p, "Summe ż", frame(&p)).unwrap();
    doc.save_as(&path).unwrap();
    // Nach dem Speichern weiterarbeiten.
    let p = paragraph(&doc, 1, "Rechnung Nummer 4711");
    doc.set_paragraph(1, &p, "Beleg", frame(&p)).unwrap();
    doc.save_as(&path).unwrap();
    let now = texts(&Document::open(&path).unwrap(), 1);
    for t in ["Eigener Text", "Summe ż", "Beleg", "Verschachtelt"] {
        // Das "ż" kommt aus einer Ersatzschrift und kann ein eigener Block sein.
        assert!(now.concat().contains(t), "{t} fehlt: {now:?}");
    }
    assert!(doc.undo().unwrap() && doc.undo().unwrap());
    doc.save_as(&path).unwrap();
    assert_eq!(texts(&Document::open(&path).unwrap(), 1)[1..], FORM_TEXTS);
    assert!(doc.redo().unwrap() && doc.redo().unwrap());
    doc.save_as(&path).unwrap();
    assert_eq!(texts(&Document::open(&path).unwrap(), 1), now);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn transparency_group_stays_closed() {
    let mut doc = fixture("form_text.pdf");
    assert!(texts(&doc, 2).is_empty());
    // Trotzdem lässt sich etwas hinzufügen, und das Formular bleibt erhalten.
    let at = pdftool_core::Point::new(72.0, 300.0);
    doc.add_text(2, at, "Neu", 12.0, pdftool_core::Color::BLACK)
        .unwrap();
    let content = reload(&doc).page_content(2).unwrap().content;
    assert!(String::from_utf8_lossy(&content).contains("/Xf1 Do"));
}
