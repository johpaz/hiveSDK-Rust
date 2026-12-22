# Office tools: Word, Excel and PowerPoint

Reading and writing of `.docx`, `.xlsx`, `.pptx` and `.pdf` inside the file sandbox of [`NativeTools`](native-tools.md). There are no auxiliary processes: the ZIP container, the XML and each format are implemented by this crate; the only new dependency is `miniz_oxide` (inflate/deflate, with `adler2`). PDF is **text** (see below). There are no old binary formats (`.doc`, `.xls`, `.ppt`), macros or embedded objects.

```js
const tools = new NativeTools({ root: '/project', office: {} });   // without `office`, these tools do not exist
await tools.execute('office_write_xlsx', { path: 'sales.xlsx', sheets: [{ name: 'Q1', data: rows }] });
const book = await tools.execute('office_read_xlsx', { path: 'sales.xlsx', sheet: 'Q1' });
```

```python
tools = NativeTools({'root': '/project', 'office': {'max_rows_per_sheet': 5000}})
```

> This document describes the read/write tools. The engine also offers in-place editing tools — `office_edit_docx`, `office_edit_xlsx` and `office_edit_pptx` — which change the XML without rebuilding the file; see the changelog (0.1.1, "Attachments") and `crates/hive-core/src/tools/office.rs`.

## Configuration (`office`)

| Field | Default | Effect |
| --- | --- | --- |
| `max_input_bytes` | 15 MiB (max. 64) | Maximum size of a file to read. |
| `max_sheets` | 50 (max. 1000) | Sheets per workbook, when reading and writing. |
| `max_rows_per_sheet` | 10,000 (max. 1,000,000) | Rows per sheet; a larger sheet is **reported** as an error, not truncated. |
| `timeout_ms` | 30,000 (max. 300,000) | Cooperative deadline; it is checked between large steps and does not interrupt a step in progress. |

Paths are relative to the root and cannot leave it (the same rules as `fs_*`); the extension must match the tool. Writes replace the file atomically and require `create_dirs: true` if the folder does not exist.

## Tools

| Tool | Input | Output |
| --- | --- | --- |
| `office_read_docx` | `path`, `include_tables` (true) | `text`, `paragraphs: [{text, style}]`, `tables: [rows × cells]`, `path` |
| `office_write_docx` | `path`, `title`, `paragraphs: [{text, type: title1\|title2\|title3\|paragraph\|list, bold, italic}]`, `tables: [{rows: [{cells}], header}]` | `path`, `bytes` |
| `office_read_xlsx` | `path`, `sheet`, `include_headers` (true), `range` (A1), `dates` (`iso`\|`serial`) | `sheets`, `data: {sheet: rows}`, `total_rows` |
| `office_write_xlsx` | `path`, `sheets: [{name, data: [objects]\|[arrays], headers}]` | `path`, `bytes` |
| `office_read_pdf` | `path`, `start_page`, `end_page` (max. 200 pages per request) | `total_pages`, `pages: [{number, text}]`, `text`, `metadata`, `warnings` |
| `office_write_pdf` | `path`, `content`, `title`, `page_size` (A4\|Letter), `margin` (0–200 pt, 50), `font_size` (6–72, 12) | `path`, `bytes`, `pages`, `replaced_characters` |
| `office_read_pptx` | `path`, `only_slide` (1-indexed) | `total_slides`, `slides: [{number, title, text, paragraphs}]` |
| `office_write_pptx` | `path`, `presentation_title`, `presentation_subtitle`, `theme: {preset, colors, fonts}`, `slides: [{title, content, points}]` | `path`, `bytes` |

The schemas reject unknown fields. The own names replace those of the reference (`office_leer_docx` → `office_read_docx`, `ruta` → `path`, etc.).

## Container security

Files are untrusted input. Before using any size, the following is checked: at most 4096 entries; 32 MiB per entry and 96 MiB in total uncompressed; an expansion ratio ≤ 200:1 on entries over 1 MiB; the CRC-32 and declared size of each entry; unique UTF-8 names of ≤ 512 bytes. Encryption, ZIP64, multi-disk archives and methods other than stored/deflate are rejected. Nothing is extracted to disk, so names are only compared. The XML is strict: **no DOCTYPE and no custom entities** (no XXE or entity expansion), depth ≤ 256 and ≤ 3 million nodes; only the five predefined entities and valid numeric references are decoded.

## Behaviour per format

**Word.** The body is read (`w:t`, tabs and line breaks), each paragraph's style (`Heading1`, `ListBullet`…) and the tables; a nested table becomes text of the cell that contains it. Headers/footers, notes, comments, text boxes and deleted text are not read. When writing, a minimal package is generated with styles (Title, Heading 1–3, List Paragraph, Table Grid), real bullets (`numbering.xml`) and a repeatable header row; short rows are padded, line breaks and tabs are kept and characters XML does not allow are dropped.

**Excel.** Numbers, booleans and strings are returned as stored. **Cells with a date or time format come out in ISO** (`2025-03-01`, `2025-03-01T14:30:00`, `14:30:00`; with `dates: "serial"` Excel's number is kept) and **formulas are returned with their cached value**: a file written by a library that did not calculate (openpyxl, for example) leaves those cells empty. With `include_headers` the first row (the first of the range, if there is one) provides the keys; empty ones are `__EMPTY`, `__EMPTY_1`…, repeated ones `name_1`…; entirely empty rows are omitted. This imitates SheetJS but **has not been compared with it**. When writing, cells are always values (text that begins with `=` is never executed), nested objects are stored as JSON text and, since `serde_json` does not keep insertion order, **columns come out alphabetically ordered unless you pass `headers`**. Excel's rules for sheet names (1–31 characters, without `[]:*?/\`, unique ignoring case, not `History`), cells of ≤ 32,767 characters and ≤ 1000 columns.

**PDF.** *Styled writing* (`office_write_pdf`): either `content` (plain text) or `blocks`: headings 1–3, paragraphs with `runs` (bold, italic, underline, colour, size, family and **links** as `/URI` http(s) annotations), bulleted or numbered lists (one nested level), **tables** (a header row repeated on every page, zebra striping, `align` and column weights, wrapping cells), quotes, code, rules, spacers and page breaks; justification, widow and orphan control, landscape, margins per side, `author`/`subject`/`title` in the metadata. `theme`: a preset (`modern`, `classic`, `corporate`, `minimal`) with overridable colours (hex) and families (`sans`, `serif`, `mono`); `header`/`footer` with left/centre/right text and `{page}`, `{pages}`, `{title}` (laid out in two passes, so "Page X of N" is exact). The fonts are the 14 standard ones (nothing is embedded), measured with Adobe's **real AFM widths** (`pdf_metrics.rs`, generated from the Core-14 AFMs; Oblique shares a table with the upright and Courier is 600), so lines break where the viewer draws them; a word wider than the column is split. WinAnsi encoding: whatever it lacks (emoji, Cyrillic, CJK, `✓`…) becomes `?` and is counted in `replaced_characters`. Up to 500 pages, 10,000 blocks, 5,000 rows × 32 columns. No images or embedded fonts.

*Reading*: an **extractor**, not a renderer. It scans all the `n g obj` (the last definition of each object wins, as in incremental updates), expands object streams, walks the page tree in order (with inherited resources) and interprets the text of the content streams. It decodes with each font's `ToUnicode` or with its simple encoding (WinAnsi, MacRoman and `Differences` with glyph names), and decides line breaks and spaces by the **position and width of the glyphs** (`Widths`, `W`/`DW`), so a `Td` that continues exactly where the previous text ended (as Chrome does) does not insert a false space. Filters: Flate, ASCIIHex and ASCII85; limits of 32 MiB per stream, 4 million characters, 2 million objects, 200 pages per request and the policy's deadline.

What it cannot read it **warns about** in `warnings` instead of inventing it: composite fonts without `ToUnicode` (their text is omitted), streams with unsupported filters (LZW, CCITT…) or with predictors, and pages with no extractable text (probably scanned images; there is no OCR). The text follows the **order of the content stream**, which usually but not always matches reading order (poppler reorders by geometry: for example, an emoji drawn with a fallback font may come out at the end of its line). Columns and tables are not reconstructed beyond separating cells with spaces.

**PowerPoint.** The title is that of the shape with a `title`/`ctrTitle` placeholder, or the first paragraph; `paragraphs` groups the runs of each paragraph (the reference returned each `a:t` loose).

When writing, presentations **have style** and it lives where it belongs, not pasted onto every shape: a *theme* (colours and typefaces), a *master* (background, accent side bar, rule under the title, title and bullet styles with the accent colour) and two *layouts* with real placeholders, **Title Slide** (a cover with its own background, band and rule) and **Title and Content**. Slides only fill placeholders and inherit everything, so in PowerPoint they can be edited, switched to another layout or given another theme without losing structure. The 16:9 ones look like this with `theme.preset`:

| preset | character |
| --- | --- |
| `modern` (default) | light background, midnight-blue titles, blue and amber accent; midnight-blue cover |
| `light` | white, sky-blue accent |
| `dark` | near-black background, light text, cyan and violet accent |
| `corporate` | white, navy blue with gold, serif titles (Georgia) |
| `warm` | cream, reddish brown and orange, serif titles |

`theme.colors` (`background`, `title`, `text`, `accent`, `accent2`, `cover_background`, `cover_text`; six hex digits) and `theme.fonts` (`title`, `body`) replace values of the preset; everything else is kept. Colours are normalized to upper case and everything is validated against the schema (an unknown preset, `#2563EB`, `red` or a font with odd characters is rejected before writing). `presentation_title` creates the cover and `presentation_subtitle` its subtitle. So that text fits without waiting for PowerPoint to shrink it, long titles and dense bodies drop one size step (titles of more than 60 characters; bodies of more than 6, 9 or 12 items or more than 450, 800 or 1200 characters); the rest inherit the master's sizes. The presets take care that body text keeps enough contrast against its background, but a custom colour can break it: that is up to whoever passes it. **There are no speaker notes, images, charts, transitions or further layouts** (section, two columns…) in the initial writer, and the schema rejects `notes` instead of ignoring it (speaker notes were added later; see the last section).

## Evidence

`crates/hive-core/tests/office.rs` (15 tests) and `tests/office_pdf.rs` (12 tests for PDF): round trip of the three formats; reading of **files written by python-docx, openpyxl and python-pptx** (`tests/fixtures/office/`); 13 hostile containers (not ZIP, wrong CRC and size, encryption, odd method, duplicates, a compression-ratio bomb, a giant entry, corrupt deflate, ZIP64, too many entries…); strict XML (DOCTYPE with an external entity, custom entities, invalid references, imbalance, nesting); sandbox, sizes, atomic replacement and symbolic links; limits on sheets, rows, names and cells; and an optional validation that opens what was generated with python-docx/openpyxl/python-pptx (`HIVE_OFFICE_PYTHON=<python with those packages>`; without it the test is skipped). In addition the three formats generated from Node were opened by hand with LibreOffice 25 (conversion to text, CSV and PDF), but that check is not automated. Style is verified by reading the generated parts (theme, master, layouts, that slides carry no colours or fonts of their own and the size steps), that python-pptx sees the layouts and placeholders, and by rendering the five presets to PNG with LibreOffice (manual visual review, not automated). One test per binding. **They were not opened with Microsoft Office** and behaviour was not compared with mammoth/SheetJS/pptxgenjs.

## PDF evidence

`tests/office_pdf.rs`: reading of PDFs from **four real producers** saved as fixtures (ReportLab, Chrome/Skia 156, LibreOffice 26.8 and Ghostscript 10.07, the last with object streams and a compressed xref); **character equality with poppler** (`pdftotext`) on the four, and poppler reading what this crate writes (skipped if it is not installed). **Styled PDF:** a 4-page report with an 80-row table checks pagination, the repeated table header, "Page X of N" on every page, metadata, real list markers (not `?`), a `/URI` link, the count of replaced characters, `pdfinfo`/`pdffonts` (Helvetica/Bold/Oblique, Times-Bold, Courier), that **no word crosses the right margin** according to `pdftotext -bbox`, and that `pdftoppm` renders it; the render was also reviewed by eye (header, justification, quote, code, zebra). Presets, landscape/Letter, very long words and invalid blocks each have their test. Encodings (WinAnsi, MacRoman, `Differences`, `uniXXXX`), text operators (`Td`, `TD`, `Tm`, `T*`, `'`, `TJ` with kerning, declared widths), composite fonts with `ToUnicode` (bfchar, bfrange and its list form) and without it, filters (Flate, abbreviated, ASCIIHex, ASCII85 and chains), a 40 MiB Flate bomb, an unsupported filter, a cyclic page tree, inherited resources, several streams per page, UTF-16 metadata, encrypted PDF, truncated and corrupted ones without panic, 5000-level nesting and ranges/limits. It was not tested with real scanned PDFs, real encrypted ones, or ones generated by Word/pdfTeX/Cairo.

## Pending

OCR, owner password and public-key encryption in PDF, PDF text with layout (columns/tables), images and embedded fonts when writing PDF, images and charts in PowerPoint, comments and footnotes in Word, differential comparison with the reference and opening in Microsoft Office. Desktop control (`computer_use`) remains pending separately (image transformations are in [artifacts.md](artifacts.md)).

## Encrypted PDFs

`office_read_pdf` opens encrypted PDFs with the standard security handler: **40- and 128-bit RC4** (revisions 2 and 3), **AES-128** (revision 4) and **AES-256** (revisions 5 and 6). Without `password` it uses the **empty** password, which is that of almost every PDF "with permissions" (copy, print…): they open without asking for it. With `password` the **user password** is tried (up to 127 characters; in revisions 2–4 only Latin-1).

```js
await call('office_read_pdf', { path: 'report.pdf' });                        // empty password
await call('office_read_pdf', { path: 'protected.pdf', password: 'secret' }); // user password
```

- **Result.** It adds `encryption` (`"RC4-40"`, `"RC4-128"`, `"AES-128"`, `"AES-256"`, or `null` if it was not encrypted) and a warning that says whether it was opened with the empty password or the given one. The password is **never returned**.
- **Clear errors.** It asks for `password` if one is needed (``give its password in `password` ``), `incorrect password` if it does not match (case-sensitive), and rejects what it does not support: public-key handlers, unknown revisions or encryption filters and damaged dictionaries. A stream whose text is cut off midway is a warning for that page (`corrupt encrypted data`), not a failure or garbage text.
- **What is decrypted.** Every stream (contents, `ToUnicode`, object streams) with its object-and-generation key, and the objects' strings (title, author…). `XRef` streams are never encrypted and `Metadata` only if `EncryptMetadata` is not `false`; a stream with a `Crypt` filter is left as is.
- **What it does not do.** It does not verify or apply permissions (it only recovers the bytes), it does not accept the **owner password** (the user one is needed), it does not open public-key encryption and it does not write encrypted PDFs. Encrypted PDFs whose cross-reference streams use PNG predictors are still not read (a general limit of the reader, not of the encryption).

**Validation.** Five revisions × two passwords (empty and "secreto"). The RC4 ones were generated by **Ghostscript**; the AES and AES-256 ones are generated by `scripts/gen_encrypted_pdfs.rs`, written from the specification and **not** from the reader, and each file was checked with poppler's `pdftotext` before being saved (including the revision 6 hash and the rejection of wrong passwords), so it is not tested only against itself. `tests/office_pdf.rs`: opening with the empty password in R2–R6 (exact text and method), decryption of strings, absent/wrong/differently-cased/correct password, text equality with poppler on all five, and five damaged PDFs (public key, revision 9, no key, unknown filter, truncated encrypted text). The primitives (RC4, MD5, AES-128) are checked with published vectors (RFC, FIPS-197). Verified on Linux x64; not with real encrypted PDFs from Acrobat or other producers.

## Excel: dates and styles

**Reading.** A number whose cell has a date or time format is returned as ISO text. What counts as a date is decided by the cell's format: the built-in identifiers (14–22, 27–36, 45–47, 50–58) and custom codes, not counting quoted text, escaped characters, colours, conditions or language tags (`"día" 0`, `[Red][<0]0.00` and `0.00%` are **not** dates). A cell with only a date gives `YYYY-MM-DD`, with a time `YYYY-MM-DDTHH:MM:SS`, and one with only a time `HH:MM:SS` (elapsed hours, `[h]:mm:ss`, go past 24). Excel's **1900 bug** is respected (day 60 is a 29 February that never existed and is shown as Excel shows it), as are the **1904** date system (`date1904`) and cells of type `d`. A serial outside Excel's range is left as a number. **Behaviour change:** before, dates always came out as numbers; now they come out as ISO by default and `dates: "serial"` returns the earlier behaviour.

**Writing.** Per sheet, `columns: [{column, format, width, bold, color, fill, align, wrap}]` (the column is named by the text of its header or by its index), `header_style: {bold, color, fill, align}`, `freeze_header` and `autofilter`. `format` is `date`, `datetime`, `time`, `integer`, `decimal`, `thousands`, `percent`, `currency`, `text` or an Excel format code (≤ 64 characters). **ISO strings in a date column are stored as real dates** (a serial number with its format); one that is not a valid date (`01/03/2025`, `2025-02-30`, a 29 February 1900, a time in a date-only column) is an error naming the cell, and nothing is written. Colours are `#RRGGBB`. Without these options the file comes out identical to before. Cells are still values: text that begins with `=` is never a formula.

**Verified:** serial↔ISO round-trip conversion for every day over two centuries, classification of 24 format codes, hand-made fixtures (1900 and 1904, 16 format cases), the written XML (columns, frozen pane, autofilter, styles), the round trip, and **LibreOffice** as an independent implementation: it shows the cells formatted as date, currency, percentage and time (opt-in: `HIVE_TEST_SOFFICE=soffice`). **It was not compared with SheetJS nor opened in Microsoft Excel**; the opt-in test with openpyxl (`HIVE_OFFICE_PYTHON`) could not be run here because it is not installed.

## Word: header and footer · PowerPoint: speaker notes

**Word.** `office_write_docx` accepts `header` and `footer` (`{text, align: left|center|right}`, up to 1000 characters) repeated on every page; the text may carry `{page}`, `{pages}` (live fields that Word updates: `PAGE` and `NUMPAGES`) and `{title}`. `office_read_docx` returns `headers` and `footers` with the fields written back as `{page}` and `{pages}`, apart from the body text. Complex fields and the headers of other sections or of the first page are not read. **Verified with LibreOffice** (opt-in, `HIVE_TEST_SOFFICE` and `pdftotext`): a long document comes out with the header on every page and a correct "Page N of M" on all of them.

**PowerPoint.** Each slide may carry `notes` (up to 100,000 characters, one paragraph per line). If any slide has them, the file includes the notes master and one notes page per slide that has them; a file without notes comes out as before. `office_read_pptx` returns `notes` per slide (separate from the slide's text). **Verified with LibreOffice**: it opens the file and exports the notes pages with the text.
