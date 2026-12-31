//! Eingebettete Seitenteile (Formular-XObjects) mit Text in den Seiteninhalt auflösen.
//!
//! Manche Programme (z. B. iText bei Rechnungen) verpacken die ganze Seite in ein Formular-XObject;
//! der Seiteninhalt besteht dann nur aus `/Xf1 Do`. Damit sich solcher Text wie normaler
//! Seitentext bearbeiten lässt, ersetzen wir das `Do` durch das, was es laut Norm bedeutet
//! (ISO 32000-1, 8.10.1): `q`, /Matrix anwenden, auf /BBox beschneiden, Inhalt, `Q`. Schriften,
//! Bilder usw. wandern mit in die Ressourcen der Seite; bei gleichen Namen bekommen sie neue.
//!
//! Das passiert nur im Modell. In die Datei kommt es erst, wenn die Seite wirklich bearbeitet wird.
//! Das XObject selbst bleibt unverändert – andere Seiten, die es auch benutzen, ändern sich nicht.
//!
//! Aufgelöst wird nur, was danach sicher gleich aussieht. Formulare mit Transparenzgruppe, Ebene
//! oder Strukturverweisen bleiben, wie sie sind; ebenso Formulare ohne sichtbaren Text
//! (Bilder darin behandelt `image_edit` als Ganzes).

use crate::content::{Item, Matrix, interpret, page_resources};
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document as PdfDoc, Object, ObjectId, Stream};

/// So tief dürfen Formulare ineinander stecken.
const MAX_DEPTH: usize = 8;
/// Obergrenze für die Operationen eines Formulars (Schutz vor „Zip-Bomben“ aus Verweisen).
const MAX_OPS: usize = 300_000;

/// Benutzt die Seite Formular-XObjects? Billige Vorprüfung, die meisten Seiten tun es nicht.
pub(crate) fn has_forms(pdf: &PdfDoc, page: ObjectId) -> bool {
    page_resources(pdf, page)
        .and_then(|res| category(pdf, res, b"XObject"))
        .is_some_and(|d| d.iter().any(|(_, o)| form_stream(pdf, o).is_some()))
}

/// Löst die Formulare einer Seite auf. `None` = nichts aufzulösen (Inhalt bleibt, wie er ist),
/// sonst neuer Inhalt und die Ressourcen dazu.
pub(crate) fn inline_page(
    pdf: &PdfDoc,
    page: ObjectId,
    content: &[u8],
) -> Option<(Vec<u8>, Dictionary)> {
    let resources = page_resources(pdf, page)?;
    let ops = Content::decode(content).ok()?.operations;
    let (ops, resources, changed) = expand(pdf, ops, resources.clone(), &mut Vec::new());
    if !changed {
        return None;
    }
    let content = Content { operations: ops }.encode().ok()?;
    Some((content, resources))
}

fn category<'a>(pdf: &'a PdfDoc, res: &'a Dictionary, name: &[u8]) -> Option<&'a Dictionary> {
    pdf.dereference(res.get(name).ok()?).ok()?.1.as_dict().ok()
}

fn lookup<'a>(pdf: &'a PdfDoc, res: &'a Dictionary, cat: &[u8], name: &[u8]) -> Option<&'a Object> {
    category(pdf, res, cat)?.get(name).ok()
}

fn form_stream<'a>(pdf: &'a PdfDoc, o: &'a Object) -> Option<&'a Stream> {
    let s = pdf.dereference(o).ok()?.1.as_stream().ok()?;
    (s.dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Form")).then_some(s)
}

/// Ersetzt in `ops` alle auflösbaren `Do`. `path` = Formulare, in denen wir gerade stecken.
fn expand(
    pdf: &PdfDoc,
    ops: Vec<Operation>,
    mut res: Dictionary,
    path: &mut Vec<ObjectId>,
) -> (Vec<Operation>, Dictionary, bool) {
    let mut out = Vec::with_capacity(ops.len());
    let mut changed = false;
    // CTM relativ zum Anfang dieses Inhalts (nur für Muster wichtig, siehe `adopt`).
    let mut ctm = Matrix::IDENTITY;
    let mut stack = Vec::new();
    let mut in_text = false;
    for op in ops {
        match op.operator.as_str() {
            "q" => stack.push(ctm),
            "Q" => ctm = stack.pop().unwrap_or(ctm),
            "cm" => {
                if let Some(m) = Matrix::from_operands(&op.operands) {
                    ctm = m.then(&ctm);
                }
            }
            "BT" => in_text = true,
            "ET" => in_text = false,
            "Do" if !in_text && out.len() < MAX_OPS => {
                let inlined = op
                    .operands
                    .first()
                    .and_then(|o| o.as_name().ok())
                    .and_then(|name| lookup(pdf, &res, b"XObject", name))
                    .and_then(|o| Some((form_stream(pdf, o)?, o.as_reference().ok()?)))
                    .and_then(|(form, id)| inline_form(pdf, form, id, &res, &ctm, path));
                if let Some((form_ops, new_res)) = inlined {
                    out.extend(form_ops);
                    res = new_res;
                    changed = true;
                    continue;
                }
            }
            _ => {}
        }
        out.push(op);
    }
    (out, res, changed)
}

/// Inhalt eines Formulars als Operationen für den umgebenden Inhalt, dazu dessen erweiterte
/// Ressourcen. `None` = lieber nicht auflösen.
fn inline_form(
    pdf: &PdfDoc,
    form: &Stream,
    id: ObjectId,
    parent: &Dictionary,
    ctm: &Matrix,
    path: &mut Vec<ObjectId>,
) -> Option<(Vec<Operation>, Dictionary)> {
    if path.len() >= MAX_DEPTH || path.contains(&id) {
        return None;
    }
    // Eigene Transparenzgruppe, Ebene, Verweise aus dem Strukturbaum, fremde Datei, PostScript.
    let special: [&[u8]; 6] = [
        b"Group",
        b"OC",
        b"StructParent",
        b"StructParents",
        b"Ref",
        b"PS",
    ];
    if special.iter().any(|k| form.dict.has(k)) {
        return None;
    }
    let matrix = match form.dict.get(b"Matrix") {
        Ok(o) => Matrix::from_operands(pdf.dereference(o).ok()?.1.as_array().ok()?)?,
        Err(_) => Matrix::IDENTITY,
    };
    let bbox = pdf
        .dereference(form.dict.get(b"BBox").ok()?)
        .ok()?
        .1
        .as_array()
        .ok()?
        .iter()
        .map(|o| pdf.dereference(o).ok()?.1.as_float().ok())
        .collect::<Option<Vec<f32>>>()?;
    let &[x0, y0, x1, y1] = bbox.as_slice() else {
        return None;
    };

    let data = if form.dict.has(b"Filter") {
        form.decompressed_content().ok()?
    } else {
        form.content.clone()
    };
    let ops = Content::decode(&data).ok()?.operations;
    if !balanced(&ops) {
        return None;
    }
    let own = match form.dict.get(b"Resources") {
        Ok(o) => Some(pdf.dereference(o).ok()?.1.as_dict().ok()?),
        Err(_) => None,
    };
    // /DefaultRGB usw. ändern Farben, ohne im Inhalt genannt zu werden.
    if own.is_some_and(|o| has_default_space(pdf, o) || has_default_space(pdf, parent)) {
        return None;
    }

    path.push(id);
    let (ops, res, _) = expand(pdf, ops, own.unwrap_or(parent).clone(), path);
    path.pop();
    if ops.len() > MAX_OPS {
        return None;
    }
    let it = interpret(pdf, ops, Some(&res), Matrix::IDENTITY);
    let has_text = it
        .items
        .iter()
        .any(|i| matches!(i, Item::Text(t) if t.glyphs.iter().any(|g| !g.text.trim().is_empty())));
    if !has_text {
        return None;
    }

    let mut merged = parent.clone();
    let same_space = matrix.then(ctm) == Matrix::IDENTITY;
    let mut out = vec![Operation::new("q", vec![])];
    if matrix != Matrix::IDENTITY {
        out.push(Operation::new(
            "cm",
            matrix.0.iter().map(|&v| Object::Real(v)).collect(),
        ));
    }
    let rect = [x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs()];
    out.push(Operation::new(
        "re",
        rect.iter().map(|&v| Object::Real(v)).collect(),
    ));
    out.push(Operation::new("W", vec![]));
    out.push(Operation::new("n", vec![]));
    for mut op in it.ops {
        adopt(pdf, &mut op, &res, &mut merged, same_space)?;
        out.push(op);
    }
    out.push(Operation::new("Q", vec![]));
    Some((out, merged))
}

/// Schließt der Inhalt alles, was er öffnet? Sonst würde er nach dem Auflösen auf den
/// Inhalt dahinter wirken.
fn balanced(ops: &[Operation]) -> bool {
    let (mut q, mut text, mut marked) = (0i32, 0i32, 0i32);
    for op in ops {
        match op.operator.as_str() {
            "q" => q += 1,
            "Q" => q -= 1,
            "BT" => text += 1,
            "ET" => text -= 1,
            "BMC" | "BDC" => marked += 1,
            "EMC" => marked -= 1,
            _ => {}
        }
        if q < 0 || !(0..=1).contains(&text) || marked < 0 {
            return false;
        }
    }
    q == 0 && text == 0 && marked == 0
}

fn has_default_space(pdf: &PdfDoc, res: &Dictionary) -> bool {
    category(pdf, res, b"ColorSpace").is_some_and(|d| {
        [&b"DefaultGray"[..], b"DefaultRGB", b"DefaultCMYK"]
            .iter()
            .any(|k| d.has(k))
    })
}

/// Übernimmt die Ressource, die `op` benutzt, nach `to` und passt den Namen in `op` an.
/// `None` = diese Operation lässt sich nicht sicher übernehmen.
fn adopt(
    pdf: &PdfDoc,
    op: &mut Operation,
    from: &Dictionary,
    to: &mut Dictionary,
    same_space: bool,
) -> Option<()> {
    let has_mcid = |o: &Object| {
        pdf.dereference(o)
            .ok()
            .and_then(|(_, o)| o.as_dict().ok())
            .is_some_and(|d| d.has(b"MCID"))
    };
    let (cat, index): (&[u8], usize) = match op.operator.as_str() {
        "Tf" => (b"Font", 0),
        "Do" => (b"XObject", 0),
        "gs" => (b"ExtGState", 0),
        "sh" => (b"Shading", 0),
        "cs" | "CS" => (b"ColorSpace", 0),
        "scn" | "SCN" if matches!(op.operands.last(), Some(Object::Name(_))) => {
            // Muster liegen im Koordinatensystem des Inhalts, in dem sie benutzt werden.
            if !same_space {
                return None;
            }
            (b"Pattern", op.operands.len() - 1)
        }
        "BDC" | "DP" => match op.operands.get(1) {
            Some(Object::Name(_)) => (b"Properties", 1),
            Some(o) if has_mcid(o) => return None,
            _ => return Some(()),
        },
        "BI" => {
            // Inline-Bild mit benanntem Farbraum: selten, bleibt unaufgelöst.
            let named = op.operands.iter().any(|o| {
                o.as_stream().is_ok_and(|s| {
                    [&b"CS"[..], b"ColorSpace"].iter().any(|k| {
                        s.dict
                            .get(k)
                            .and_then(Object::as_name)
                            .is_ok_and(|n| lookup(pdf, from, b"ColorSpace", n).is_some())
                    })
                })
            });
            return (!named).then_some(());
        }
        _ => return Some(()),
    };
    let name = op.operands.get(index)?.as_name().ok()?.to_vec();
    let Some(object) = lookup(pdf, from, cat, &name) else {
        // Farbräume wie /DeviceRGB und /Pattern stehen nicht in den Ressourcen.
        return (cat == b"ColorSpace").then_some(());
    };
    if cat == b"Properties" && has_mcid(object) {
        return None;
    }
    if cat == b"Font" {
        // Type3-Schriften ohne eigene Ressourcen benutzen die der Umgebung.
        let font = pdf.dereference(object).ok()?.1.as_dict().ok()?;
        if font.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Type3")
            && !font.has(b"Resources")
        {
            return None;
        }
    }
    let new_name = add_resource(pdf, to, cat, &name, object);
    op.operands[index] = Object::Name(new_name);
    Some(())
}

/// Trägt `object` in die Kategorie ein – unter dem alten Namen, wenn der frei ist (oder schon
/// dasselbe bezeichnet), sonst unter einem neuen. Liefert den Namen.
fn add_resource(
    pdf: &PdfDoc,
    res: &mut Dictionary,
    cat: &[u8],
    name: &[u8],
    object: &Object,
) -> Vec<u8> {
    let mut dict = category(pdf, res, cat).cloned().unwrap_or_default();
    let mut new_name = name.to_vec();
    let mut i = 1;
    loop {
        match dict.get(&new_name) {
            Ok(existing) if existing == object => return new_name,
            Ok(_) => {
                new_name = name.to_vec();
                new_name.extend_from_slice(format!("x{i}").as_bytes());
                i += 1;
            }
            Err(_) => break,
        }
    }
    dict.set(new_name.clone(), object.clone());
    res.set(cat, dict);
    new_name
}
