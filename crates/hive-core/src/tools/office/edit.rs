//! In-place editing of Word, PowerPoint and Excel files.
//!
//! Only the XML parts that must change are rewritten; every other part of the
//! container (styles, images, charts, headers, themes, masters…) is copied byte for
//! byte, so the document keeps its look. Reading and rewriting through a document
//! model would lose those. The caller always saves a copy, never the original.
//!
//! * Word and PowerPoint: text replacement that works even when the editor split the
//!   text into several runs with different formatting (the replacement takes the
//!   formatting of the run where the match starts), plus appended paragraphs in Word.
//! * Excel: set cells directly in the sheet XML, keeping the cell style, merged cells,
//!   charts and drawings. The calculation chain is dropped and a full recalculation is
//!   requested on open, because it may reference cells that stopped being formulas.
use super::{
    Deadline, invalid,
    pptx::{notes_part, slides_in_order},
    xml::{self, Event, attr, escape},
    zip::{Archive, Writer},
};
use crate::Result;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const MAX_CHANGES: usize = 2000;
const MAX_PART_CHARS: usize = 20_000_000;
const MAX_TEXT: usize = 1_000_000;

// ---- small, quote-aware XML scanning over the raw text -----------------------------

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Index of the `>` that ends the tag whose name starts at `from`, ignoring `>` inside quotes.
fn tag_end(s: &str, from: usize) -> Option<usize> {
    let mut quote = None;
    for (offset, byte) in s.as_bytes().get(from..)?.iter().enumerate() {
        match (quote, byte) {
            (Some(q), b) if *b == q => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(*byte),
            (None, b'>') => return Some(from + offset),
            _ => {}
        }
    }
    None
}

#[derive(Debug)]
struct Element {
    start: usize,
    /// Exclusive end, after the closing tag.
    end: usize,
    /// Exclusive end of the opening tag.
    open_end: usize,
    self_closed: bool,
}

/// Elements named `name` in `s[from..to]`, in order. `<c` does not match `<cfRule`: the name must end
/// at a separator.
fn elements(s: &str, name: &str, from: usize, to: usize) -> Vec<Element> {
    let (open, close) = (format!("<{name}"), format!("</{name}>"));
    let mut out = Vec::new();
    let mut at = from;
    while at < to {
        let Some(found) = s[at..to].find(&open) else {
            break;
        };
        let start = at + found;
        let after = start + open.len();
        if !matches!(
            s.as_bytes().get(after),
            Some(b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/')
        ) {
            at = after;
            continue;
        }
        let Some(gt) = tag_end(s, after) else { break };
        let open_end = gt + 1;
        if s.as_bytes()[gt - 1] == b'/' {
            out.push(Element {
                start,
                end: open_end,
                open_end,
                self_closed: true,
            });
            at = open_end;
            continue;
        }
        let Some(rel) = s[open_end..to].find(&close) else {
            break;
        };
        let end = open_end + rel + close.len();
        out.push(Element {
            start,
            end,
            open_end,
            self_closed: false,
        });
        at = end;
    }
    out
}

fn tag_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!(" {name}=\"");
    let from = tag.find(&needle)? + needle.len();
    let rest = &tag[from..];
    Some(&rest[..rest.find('"')?])
}

fn remove_attr(tag: &str, name: &str) -> String {
    let needle = format!(" {name}=\"");
    match tag.find(&needle) {
        Some(from) => {
            let value = from + needle.len();
            match tag[value..].find('"') {
                Some(close) => format!("{}{}", &tag[..from], &tag[value + close + 1..]),
                None => tag.to_owned(),
            }
        }
        None => tag.to_owned(),
    }
}

// ---- shared: copy a container, swapping some parts --------------------------------

fn rewrite(
    archive: &Archive,
    changed: &BTreeMap<String, Vec<u8>>,
    removed: &[String],
) -> Result<Vec<u8>> {
    let names: Vec<String> = archive.names().map(str::to_owned).collect();
    let mut writer = Writer::default();
    for name in names {
        if removed.contains(&name) {
            continue;
        }
        match changed.get(&name) {
            Some(data) => writer.add(&name, data)?,
            None => writer.add(&name, &archive.read(&name)?)?,
        }
    }
    writer.finish()
}

fn part(archive: &Archive, name: &str, what: &str) -> Result<String> {
    if !archive.contains(name) {
        return Err(invalid(&format!("not a valid {what} (missing {name})")));
    }
    let text = archive.read_text(name)?;
    if text.len() > MAX_PART_CHARS {
        return Err(invalid(&format!("{name} is too large to edit")));
    }
    Ok(text)
}

struct Replacement {
    find: String,
    replace: String,
    slide: Option<u64>,
}

fn replacements(args: &Value) -> Result<Vec<Replacement>> {
    let list = args["replacements"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    if list.len() > MAX_CHANGES {
        return Err(invalid("too many replacements in one call"));
    }
    list.iter()
        .map(|item| {
            let find = item["find"].as_str().unwrap_or_default();
            if find.is_empty() || find.len() > MAX_TEXT {
                return Err(invalid("every replacement needs a non-empty `find` text"));
            }
            let replace = item["replace"].as_str().unwrap_or_default();
            if replace.len() > MAX_TEXT {
                return Err(invalid("`replace` text is too long"));
            }
            Ok(Replacement {
                find: find.to_owned(),
                replace: replace.to_owned(),
                slide: item["slide"].as_u64(),
            })
        })
        .collect()
}

// ---- text replacement inside a paragraph ------------------------------------------

struct Run {
    open_start: usize,
    text_start: usize,
    close_end: usize,
    text: String,
}

/// Replace every occurrence of `find` in one paragraph (`<w:p>` or `<a:p>`), whose text lives in `tag` runs
/// (`w:t` or `a:t`). The paragraph text is the runs joined; a match is written into the run where it starts
/// and removed from the runs it spans, so it keeps the formatting of its first character. Returns the new
/// paragraph XML and the number of matches. Runs that do not change are left byte for byte.
pub(super) fn replace_in_paragraph(
    paragraph: &str,
    find: &str,
    replacement: &str,
    tag: &str,
) -> (String, usize) {
    if find.is_empty() {
        return (paragraph.to_owned(), 0);
    }
    let close_len = tag.len() + 3; // `</` + tag + `>`
    let runs: Vec<Run> = elements(paragraph, tag, 0, paragraph.len())
        .into_iter()
        .filter(|e| !e.self_closed)
        .map(|e| Run {
            open_start: e.start,
            text_start: e.open_end,
            close_end: e.end,
            text: unescape(&paragraph[e.open_end..e.end - close_len]),
        })
        .collect();
    let joined: String = runs.iter().map(|run| run.text.as_str()).collect();
    let mut starts = Vec::new();
    let mut from = 0;
    while let Some(found) = joined[from..].find(find) {
        starts.push(from + found);
        from += found + find.len();
    }
    if starts.is_empty() {
        return (paragraph.to_owned(), 0);
    }
    let mut offsets = Vec::with_capacity(runs.len());
    let mut sum = 0;
    for run in &runs {
        offsets.push(sum);
        sum += run.text.len();
    }
    let mut texts: Vec<String> = runs.iter().map(|run| run.text.clone()).collect();
    let mut changed = vec![false; runs.len()];
    // Right to left, so a change never shifts the offsets of an earlier match.
    for &start in starts.iter().rev() {
        let end = start + find.len();
        let mut first = true;
        for (k, run) in runs.iter().enumerate() {
            let (a, b) = (offsets[k], offsets[k] + run.text.len());
            if b <= start || a >= end {
                continue;
            }
            let (local_start, local_end) = (start.max(a) - a, end.min(b) - a);
            let text = &texts[k];
            texts[k] = format!(
                "{}{}{}",
                &text[..local_start],
                if first { replacement } else { "" },
                &text[local_end..]
            );
            changed[k] = true;
            first = false;
        }
    }
    let mut out = paragraph.to_owned();
    for k in (0..runs.len()).rev() {
        if !changed[k] {
            continue;
        }
        let run = &runs[k];
        let mut open = paragraph[run.open_start..run.text_start].to_owned();
        // Word trims the edges of a run unless it says to keep them; `<a:t>` has no such attribute.
        if tag == "w:t" && !open.contains("xml:space") {
            open.insert_str(open.len() - 1, " xml:space=\"preserve\"");
        }
        out.replace_range(
            run.open_start..run.close_end,
            &format!("{open}{}</{tag}>", escape(&texts[k])),
        );
    }
    (out, starts.len())
}

fn map_paragraphs(xml: &str, tag: &str, mut apply: impl FnMut(&str) -> String) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut last = 0;
    for paragraph in elements(xml, tag, 0, xml.len()) {
        if paragraph.self_closed {
            continue;
        }
        out.push_str(&xml[last..paragraph.start]);
        out.push_str(&apply(&xml[paragraph.start..paragraph.end]));
        last = paragraph.end;
    }
    out.push_str(&xml[last..]);
    out
}

fn replace_everywhere(
    xml: &str,
    replacement: &Replacement,
    tag_paragraph: &str,
    tag_run: &str,
) -> (String, usize) {
    let mut total = 0;
    let out = map_paragraphs(xml, tag_paragraph, |paragraph| {
        let (changed, count) =
            replace_in_paragraph(paragraph, &replacement.find, &replacement.replace, tag_run);
        total += count;
        changed
    });
    (out, total)
}

// ---- Word -------------------------------------------------------------------------

/// Append paragraphs before the last `<w:sectPr>` (the body's page setup), or before `</w:body>`.
fn insert_paragraphs(xml: &str, texts: &[String]) -> String {
    let paragraphs: String = texts
        .iter()
        .map(|text| {
            format!(
                "<w:p><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                escape(text)
            )
        })
        .collect();
    let mut at = None;
    let mut from = 0;
    while let Some(found) = xml[from..].find("<w:sectPr") {
        let position = from + found;
        if matches!(
            xml.as_bytes().get(position + 9),
            Some(b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/')
        ) {
            at = Some(position);
        }
        from = position + 9;
    }
    let at = at.or_else(|| xml.rfind("</w:body>")).unwrap_or(xml.len());
    format!("{}{}{}", &xml[..at], paragraphs, &xml[at..])
}

pub(super) fn edit_docx(
    bytes: &[u8],
    args: &Value,
    deadline: &Deadline,
) -> Result<(Vec<u8>, Value)> {
    let list = replacements(args)?;
    let append: Vec<String> = args["append_paragraphs"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if list.is_empty() && append.is_empty() {
        return Err(invalid("give `replacements` and/or `append_paragraphs`"));
    }
    if append.len() > MAX_CHANGES || append.iter().any(|text| text.len() > MAX_TEXT) {
        return Err(invalid("too many or too long appended paragraphs"));
    }
    let archive = Archive::open(bytes)?;
    let mut xml = part(&archive, "word/document.xml", "Word document")?;
    let mut summary = Vec::new();
    let mut found = 0;
    for replacement in &list {
        deadline.check("editing the document")?;
        let (next, count) = replace_everywhere(&xml, replacement, "w:p", "w:t");
        xml = next;
        found += count;
        summary.push(json!({"find":replacement.find,"count":count}));
    }
    if !append.is_empty() {
        xml = insert_paragraphs(&xml, &append);
    }
    if found == 0 && append.is_empty() {
        return Err(invalid(
            "none of the texts to find appear in the document body",
        ));
    }
    let changed = BTreeMap::from([("word/document.xml".to_owned(), xml.into_bytes())]);
    Ok((
        rewrite(&archive, &changed, &[])?,
        json!({"replacements":summary,"paragraphs_added":append.len()}),
    ))
}

// ---- PowerPoint -------------------------------------------------------------------

pub(super) fn edit_pptx(
    bytes: &[u8],
    args: &Value,
    deadline: &Deadline,
) -> Result<(Vec<u8>, Value)> {
    let list = replacements(args)?;
    if list.is_empty() {
        return Err(invalid("give at least one replacement in `replacements`"));
    }
    let include_notes = args["include_notes"].as_bool() == Some(true);
    let archive = Archive::open(bytes)?;
    let slides = slides_in_order(&archive)?;
    if slides.is_empty() {
        return Err(invalid("the presentation has no slides"));
    }
    let mut counts = vec![0usize; list.len()];
    let mut changed = BTreeMap::new();
    let apply = |xml: &str, number: u64, counts: &mut [usize]| -> String {
        let mut out = xml.to_owned();
        for (index, replacement) in list.iter().enumerate() {
            if replacement.slide.is_some_and(|only| only != number) {
                continue;
            }
            let (next, count) = replace_everywhere(&out, replacement, "a:p", "a:t");
            counts[index] += count;
            out = next;
        }
        out
    };
    for (position, name) in slides.iter().enumerate() {
        deadline.check("editing the presentation")?;
        let number = position as u64 + 1;
        let xml = part(&archive, name, "PowerPoint presentation")?;
        let edited = apply(&xml, number, &mut counts);
        if edited != xml {
            changed.insert(name.clone(), edited.into_bytes());
        }
        if include_notes && let Some(notes) = notes_part(&archive, name)? {
            let xml = part(&archive, &notes, "PowerPoint presentation")?;
            let edited = apply(&xml, number, &mut counts);
            if edited != xml {
                changed.insert(notes, edited.into_bytes());
            }
        }
    }
    if counts.iter().all(|count| *count == 0) {
        return Err(invalid(
            "none of the texts to find appear in the selected slides",
        ));
    }
    let summary: Vec<Value> = list
        .iter()
        .zip(&counts)
        .map(|(r, count)| json!({"find":r.find,"slide":r.slide,"count":count}))
        .collect();
    Ok((
        rewrite(&archive, &changed, &[])?,
        json!({"replacements":summary}),
    ))
}

// ---- Excel ------------------------------------------------------------------------

struct CellChange {
    sheet: String,
    cell: String,
    value: Option<Value>,
    formula: Option<String>,
}

fn column_number(letters: &str) -> u32 {
    letters
        .bytes()
        .fold(0, |n, b| n * 26 + u32::from(b.to_ascii_uppercase() - b'@'))
}

fn column_letters(mut number: u32) -> String {
    let mut letters = Vec::new();
    while number > 0 {
        letters.push(b'A' + ((number - 1) % 26) as u8);
        number = (number - 1) / 26;
    }
    letters.reverse();
    String::from_utf8(letters).unwrap_or_default()
}

/// `"b7"` → (2, 7, "B"). Limits are Excel's: columns up to XFD, rows up to 1048576.
fn parse_reference(reference: &str) -> Option<(u32, u32, String)> {
    let split = reference.find(|c: char| c.is_ascii_digit())?;
    let (letters, digits) = reference.split_at(split);
    if letters.is_empty()
        || letters.len() > 3
        || !letters.bytes().all(|b| b.is_ascii_alphabetic())
        || digits.is_empty()
        || digits.len() > 7
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let (column, row) = (column_number(letters), digits.parse::<u32>().ok()?);
    ((1..=16384).contains(&column) && (1..=1_048_576).contains(&row))
        .then(|| (column, row, letters.to_ascii_uppercase()))
}

fn build_cell(reference: &str, style: Option<&str>, change: &CellChange) -> String {
    let s = style.map(|v| format!(" s=\"{v}\"")).unwrap_or_default();
    if let Some(formula) = change
        .formula
        .as_deref()
        .map(str::trim)
        .filter(|f| !f.is_empty())
    {
        return format!(
            "<c r=\"{reference}\"{s}><f>{}</f></c>",
            escape(formula.strip_prefix('=').unwrap_or(formula))
        );
    }
    match &change.value {
        None | Some(Value::Null) => format!("<c r=\"{reference}\"{s}/>"),
        Some(Value::String(text)) if text.is_empty() => format!("<c r=\"{reference}\"{s}/>"),
        Some(Value::Bool(flag)) => {
            format!(
                "<c r=\"{reference}\"{s} t=\"b\"><v>{}</v></c>",
                u8::from(*flag)
            )
        }
        Some(Value::Number(number)) => format!("<c r=\"{reference}\"{s}><v>{number}</v></c>"),
        // Text goes in as an inline string, leaving the workbook's shared strings alone. A text that
        // starts with `=` is never evaluated as a formula.
        Some(Value::String(text)) => format!(
            "<c r=\"{reference}\"{s} t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>",
            escape(text)
        ),
        Some(other) => format!(
            "<c r=\"{reference}\"{s} t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>",
            escape(&other.to_string())
        ),
    }
}

fn rewrite_row(row: &str, column: u32, reference: &str, change: &CellChange) -> String {
    let open_end = tag_end(row, 0).map_or(row.len(), |gt| gt + 1);
    let self_closed = row[..open_end].ends_with("/>");
    let head = if self_closed {
        format!("{}>", row[..open_end - 2].trim_end())
    } else {
        row[..open_end].to_owned()
    };
    // `spans` is optional and would be wrong once a column is added.
    let head = remove_attr(&head, "spans");
    let interior = if self_closed {
        ""
    } else {
        &row[open_end..row.len() - "</row>".len()]
    };
    let cells = elements(interior, "c", 0, interior.len());
    let existing = cells.iter().find(|cell| {
        tag_attr(&interior[cell.start..cell.open_end], "r")
            .is_some_and(|r| r.eq_ignore_ascii_case(reference))
    });
    if let Some(cell) = existing {
        let style = tag_attr(&interior[cell.start..cell.open_end], "s").map(str::to_owned);
        return format!(
            "{head}{}{}{}</row>",
            &interior[..cell.start],
            build_cell(reference, style.as_deref(), change),
            &interior[cell.end..]
        );
    }
    let at = cells
        .iter()
        .find(|cell| {
            tag_attr(&interior[cell.start..cell.open_end], "r")
                .and_then(parse_reference)
                .is_some_and(|(c, ..)| c > column)
        })
        .map_or(interior.len(), |cell| cell.start);
    format!(
        "{head}{}{}{}</row>",
        &interior[..at],
        build_cell(reference, None, change),
        &interior[at..]
    )
}

/// `<dimension ref>` declares the used range; a cell outside it is ignored by some readers.
fn expand_dimension(xml: &str, column: u32, row: u32) -> String {
    let Some(element) = elements(xml, "dimension", 0, xml.len()).into_iter().next() else {
        return xml.to_owned();
    };
    let tag = &xml[element.start..element.open_end];
    let Some(value) = tag_attr(tag, "ref") else {
        return xml.to_owned();
    };
    let (first, last) = value.split_once(':').unwrap_or((value, value));
    let (Some((c1, r1, _)), Some((c2, r2, _))) = (parse_reference(first), parse_reference(last))
    else {
        return xml.to_owned();
    };
    let new = format!(
        "{}{}:{}{}",
        column_letters(c1.min(column)),
        r1.min(row),
        column_letters(c2.max(column)),
        r2.max(row)
    );
    let patched = tag.replacen(&format!("ref=\"{value}\""), &format!("ref=\"{new}\""), 1);
    format!(
        "{}{}{}",
        &xml[..element.start],
        patched,
        &xml[element.open_end..]
    )
}

fn apply_cell(xml: &str, change: &CellChange) -> Result<String> {
    let (column, row, letters) =
        parse_reference(&change.cell).ok_or_else(|| invalid("invalid cell reference"))?;
    let reference = format!("{letters}{row}");
    let data = elements(xml, "sheetData", 0, xml.len())
        .into_iter()
        .next()
        .ok_or_else(|| invalid("unsupported sheet (no sheetData)"))?;
    let (open_tag, body) = if data.self_closed {
        (
            format!("{}>", xml[data.start..data.open_end - 2].trim_end()),
            "",
        )
    } else {
        (
            xml[data.start..data.open_end].to_owned(),
            &xml[data.open_end..data.end - "</sheetData>".len()],
        )
    };
    let rows = elements(body, "row", 0, body.len());
    let row_number =
        |r: &Element| tag_attr(&body[r.start..r.open_end], "r").and_then(|v| v.parse::<u32>().ok());
    let new_body = if let Some(target) = rows.iter().find(|r| row_number(r) == Some(row)) {
        format!(
            "{}{}{}",
            &body[..target.start],
            rewrite_row(&body[target.start..target.end], column, &reference, change),
            &body[target.end..]
        )
    } else {
        let at = rows
            .iter()
            .find(|r| row_number(r).is_some_and(|n| n > row))
            .map_or(body.len(), |r| r.start);
        format!(
            "{}<row r=\"{row}\">{}</row>{}",
            &body[..at],
            build_cell(&reference, None, change),
            &body[at..]
        )
    };
    let patched = format!(
        "{}{}{}</sheetData>{}",
        &xml[..data.start],
        open_tag,
        new_body,
        &xml[data.end..]
    );
    Ok(expand_dimension(&patched, column, row))
}

/// Sheet name → part path, from `xl/workbook.xml` and its relationships.
fn sheet_parts(archive: &Archive) -> Result<BTreeMap<String, String>> {
    let workbook = part(archive, "xl/workbook.xml", "Excel workbook")?;
    let rels = part(archive, "xl/_rels/workbook.xml.rels", "Excel workbook")?;
    let mut targets = BTreeMap::new();
    for event in xml::parse(&rels)? {
        if let Event::Empty { name, attrs } | Event::Start { name, attrs } = event
            && name == "Relationship"
            && let (Some(id), Some(target)) = (attr(&attrs, "Id"), attr(&attrs, "Target"))
        {
            targets.insert(id.to_owned(), target.to_owned());
        }
    }
    let mut sheets = BTreeMap::new();
    for event in xml::parse(&workbook)? {
        if let Event::Empty { name, attrs } | Event::Start { name, attrs } = event
            && name == "sheet"
            && let (Some(sheet), Some(id)) = (attr(&attrs, "name"), attr(&attrs, "r:id"))
            && let Some(target) = targets.get(id)
        {
            let path = target.strip_prefix('/').map_or_else(
                || format!("xl/{}", target.trim_start_matches("./")),
                str::to_owned,
            );
            sheets.insert(sheet.to_owned(), path);
        }
    }
    Ok(sheets)
}

fn remove_elements_mentioning(xml: &str, name: &str, needle: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut last = 0;
    for element in elements(xml, name, 0, xml.len()) {
        if xml[element.start..element.end].contains(needle) {
            out.push_str(&xml[last..element.start]);
            last = element.end;
        }
    }
    out.push_str(&xml[last..]);
    out
}

/// Ask Excel to recalculate everything on open; the workbook's `calcPr` must stay in schema order.
fn request_recalculation(workbook: &str) -> String {
    if let Some(calc) = elements(workbook, "calcPr", 0, workbook.len())
        .into_iter()
        .next()
    {
        let tag = &workbook[calc.start..calc.open_end];
        let patched = match tag_attr(tag, "fullCalcOnLoad") {
            Some(value) => tag.replacen(
                &format!("fullCalcOnLoad=\"{value}\""),
                "fullCalcOnLoad=\"1\"",
                1,
            ),
            None => tag.replacen("<calcPr", "<calcPr fullCalcOnLoad=\"1\"", 1),
        };
        return format!(
            "{}{}{}",
            &workbook[..calc.start],
            patched,
            &workbook[calc.open_end..]
        );
    }
    // Elements that come after `calcPr` in the schema.
    let at = [
        "<oleSize",
        "<customWorkbookViews",
        "<pivotCaches",
        "<smartTagPr",
        "<smartTagTypes",
        "<webPublishing",
        "<fileRecoveryPr",
        "<webPublishObjects",
        "<extLst",
        "</workbook>",
    ]
    .iter()
    .filter_map(|marker| workbook.find(marker))
    .min()
    .unwrap_or(workbook.len());
    format!(
        "{}<calcPr fullCalcOnLoad=\"1\"/>{}",
        &workbook[..at],
        &workbook[at..]
    )
}

pub(super) fn edit_xlsx(
    bytes: &[u8],
    args: &Value,
    deadline: &Deadline,
) -> Result<(Vec<u8>, Value)> {
    let list = args["changes"].as_array().map_or(&[][..], Vec::as_slice);
    if list.is_empty() {
        return Err(invalid("give at least one change in `changes`"));
    }
    if list.len() > MAX_CHANGES {
        return Err(invalid("too many changes in one call"));
    }
    let archive = Archive::open(bytes)?;
    let sheets = sheet_parts(&archive)?;
    let mut by_part: BTreeMap<String, String> = BTreeMap::new();
    let (mut applied, mut skipped) = (Vec::new(), Vec::new());
    for item in list {
        deadline.check("editing the workbook")?;
        let change = CellChange {
            sheet: item["sheet"].as_str().unwrap_or_default().to_owned(),
            cell: item["cell"].as_str().unwrap_or_default().to_owned(),
            value: item.get("value").cloned(),
            formula: item["formula"].as_str().map(str::to_owned),
        };
        let label = format!("{}!{}", change.sheet, change.cell);
        let Some(path) = sheets.get(&change.sheet) else {
            skipped.push(format!("{label} (no such sheet)"));
            continue;
        };
        if parse_reference(&change.cell).is_none() {
            skipped.push(format!("{label} (invalid cell reference)"));
            continue;
        }
        if change
            .formula
            .as_deref()
            .is_none_or(|f| f.trim().is_empty())
            && change.value.is_none()
        {
            skipped.push(format!("{label} (needs `value` or `formula`)"));
            continue;
        }
        if !by_part.contains_key(path) {
            by_part.insert(path.clone(), part(&archive, path, "Excel workbook")?);
        }
        let current = by_part.get(path).cloned().unwrap_or_default();
        match apply_cell(&current, &change) {
            Ok(next) => {
                by_part.insert(path.clone(), next);
                applied.push(label.to_uppercase_cell());
            }
            Err(error) => skipped.push(format!("{label} ({error})")),
        }
    }
    if applied.is_empty() {
        return Err(invalid(&format!(
            "no change was applied. {}",
            skipped.join("; ")
        )));
    }
    let mut changed: BTreeMap<String, Vec<u8>> = by_part
        .into_iter()
        .map(|(name, xml)| (name, xml.into_bytes()))
        .collect();
    // Any edit can leave the calculation chain pointing at a cell that is no longer a formula, which Excel
    // reports as a damaged file: drop it, and ask for a full recalculation on open.
    let mut removed = Vec::new();
    if archive.contains("xl/calcChain.xml") {
        removed.push("xl/calcChain.xml".to_owned());
        for (name, element) in [
            ("[Content_Types].xml", "Override"),
            ("xl/_rels/workbook.xml.rels", "Relationship"),
        ] {
            if archive.contains(name) {
                let xml = archive.read_text(name)?;
                changed.insert(
                    name.to_owned(),
                    remove_elements_mentioning(&xml, element, "calcChain").into_bytes(),
                );
            }
        }
    }
    let workbook = archive.read_text("xl/workbook.xml")?;
    changed.insert(
        "xl/workbook.xml".to_owned(),
        request_recalculation(&workbook).into_bytes(),
    );
    Ok((
        rewrite(&archive, &changed, &removed)?,
        json!({"cells_changed":applied.len(),"cells":applied,"skipped":skipped}),
    ))
}

/// `Sheet!b2` → `Sheet!B2` in the summary.
trait UppercaseCell {
    fn to_uppercase_cell(&self) -> String;
}
impl UppercaseCell for String {
    fn to_uppercase_cell(&self) -> String {
        match self.rsplit_once('!') {
            Some((sheet, cell)) => format!("{sheet}!{}", cell.to_ascii_uppercase()),
            None => self.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_match_split_across_runs_keeps_the_formatting_of_its_first_run() {
        let paragraph = "<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Hola Mun</w:t></w:r><w:r><w:t>do cruel</w:t></w:r></w:p>";
        let (out, count) = replace_in_paragraph(paragraph, "Mundo", "Colombia", "w:t");
        assert_eq!(count, 1);
        assert!(out.contains("<w:b/>"));
        assert!(out.contains("Hola Colombia"));
        assert!(out.contains(" cruel"));
    }

    #[test]
    fn replacements_are_escaped_and_unchanged_runs_stay_byte_for_byte() {
        let paragraph = "<w:p><w:r><w:t>a &amp; b</w:t></w:r><w:r><w:t>fin &#10;</w:t></w:r></w:p>";
        let (out, count) = replace_in_paragraph(paragraph, "a", "<x>", "w:t");
        assert_eq!(count, 1);
        assert!(out.contains("&lt;x&gt; &amp; b"));
        // The run that did not change keeps its raw text, including the numeric reference.
        assert!(out.contains("<w:t>fin &#10;</w:t>"));
    }

    #[test]
    fn powerpoint_runs_do_not_get_an_xml_space_attribute() {
        let paragraph = "<a:p><a:r><a:t>Plan</a:t></a:r></a:p>";
        let (out, _) = replace_in_paragraph(paragraph, "Plan", "Meta", "a:t");
        assert_eq!(out, "<a:p><a:r><a:t>Meta</a:t></a:r></a:p>");
    }

    #[test]
    fn tab_elements_are_not_mistaken_for_text_runs() {
        let paragraph = "<w:p><w:r><w:tab/><w:t>x</w:t></w:r></w:p>";
        assert_eq!(replace_in_paragraph(paragraph, "x", "y", "w:t").1, 1);
        assert_eq!(
            elements("<w:tbl><w:t>a</w:t></w:tbl>", "w:t", 0, 27).len(),
            1
        );
    }

    #[test]
    fn references_follow_excel_limits() {
        assert_eq!(parse_reference("b7"), Some((2, 7, "B".into())));
        assert_eq!(parse_reference("AB10").map(|r| r.0), Some(28));
        assert_eq!(parse_reference("XFD1048576").map(|r| r.0), Some(16384));
        assert!(parse_reference("XFE1").is_none());
        assert!(parse_reference("A0").is_none());
        assert!(parse_reference("1A").is_none());
        assert_eq!(column_letters(28), "AB");
    }

    fn change(cell: &str, value: Value) -> CellChange {
        CellChange {
            sheet: "H".into(),
            cell: cell.into(),
            value: Some(value),
            formula: None,
        }
    }

    #[test]
    fn a_cell_keeps_its_style_and_new_cells_and_rows_land_in_order() {
        let sheet = "<worksheet><dimension ref=\"A1:C1\"/><sheetData><row r=\"1\" spans=\"1:3\"><c r=\"A1\" s=\"3\" t=\"s\"><v>0</v></c><c r=\"C1\"><v>5</v></c></row><row r=\"3\"><c r=\"A3\"><v>1</v></c></row></sheetData><mergeCells count=\"1\"/></worksheet>";
        let mut xml = apply_cell(sheet, &change("A1", json!("Nuevo"))).unwrap();
        assert!(xml.contains(
            "<c r=\"A1\" s=\"3\" t=\"inlineStr\"><is><t xml:space=\"preserve\">Nuevo</t></is></c>"
        ));
        xml = apply_cell(&xml, &change("B1", json!(7))).unwrap();
        assert!(xml.find("r=\"A1\"") < xml.find("r=\"B1\""));
        assert!(xml.find("r=\"B1\"") < xml.find("r=\"C1\""));
        assert!(!xml.contains("spans="));
        xml = apply_cell(&xml, &change("A2", json!(true))).unwrap();
        assert!(xml.find("<row r=\"1\"") < xml.find("<row r=\"2\""));
        assert!(xml.find("<row r=\"2\"") < xml.find("<row r=\"3\""));
        assert!(xml.contains("<c r=\"A2\" t=\"b\"><v>1</v></c>"));
        assert!(xml.contains("<mergeCells"));
        let far = apply_cell(sheet, &change("E9", json!(1))).unwrap();
        assert!(far.contains("<dimension ref=\"A1:E9\"/>"));
    }

    #[test]
    fn text_is_escaped_never_a_formula_and_empty_sheetdata_is_supported() {
        let empty = "<worksheet><sheetData/></worksheet>";
        let xml = apply_cell(empty, &change("A1", json!("=1+1 <b> & más"))).unwrap();
        assert!(xml.contains("=1+1 &lt;b&gt; &amp; más"));
        assert!(!xml.contains("<f>"));
        let formula = apply_cell(
            empty,
            &CellChange {
                sheet: "H".into(),
                cell: "A1".into(),
                value: None,
                formula: Some("=SUM(B1:B2)".into()),
            },
        )
        .unwrap();
        assert!(formula.contains("<f>SUM(B1:B2)</f>"));
    }

    #[test]
    fn calcpr_is_inserted_in_schema_order() {
        let with_ext = "<workbook><sheets/><extLst/></workbook>";
        let out = request_recalculation(with_ext);
        assert!(out.find("<calcPr").unwrap() < out.find("<extLst").unwrap());
        assert_eq!(
            request_recalculation(
                "<workbook><calcPr calcId=\"1\" fullCalcOnLoad=\"0\"/></workbook>"
            ),
            "<workbook><calcPr calcId=\"1\" fullCalcOnLoad=\"1\"/></workbook>"
        );
    }
}
