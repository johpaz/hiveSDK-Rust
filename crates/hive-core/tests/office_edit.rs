#![cfg(feature = "tools")]
//! `office_edit_*`: change an existing document in place and save a copy.
use hive_agent_core::{Error, provider::CancellationToken, tools::NativeTools};
use serde_json::{Value, json};
use std::path::Path;

fn tools(dir: &Path) -> NativeTools {
    NativeTools::from_json(json!({"root":dir,"office":{}})).unwrap()
}
async fn call(tools: &NativeTools, name: &str, arguments: Value) -> Result<Value, Error> {
    tools
        .execute_tool(name, arguments, &CancellationToken::new())
        .await
}
fn message(error: Error) -> String {
    match error {
        Error::Input(message) | Error::State(message) => message,
        other => other.to_string(),
    }
}

#[tokio::test]
async fn word_text_is_replaced_in_a_copy_and_the_original_is_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let tools = tools(dir.path());
    call(
        &tools,
        "office_write_docx",
        json!({"path":"carta.docx","title":"Carta","paragraphs":[
        {"text":"Estimado cliente, gracias."},{"text":"El cliente recibirá un mensaje."}]}),
    )
    .await
    .unwrap();
    let before = std::fs::read(dir.path().join("carta.docx")).unwrap();

    let edited = call(
        &tools,
        "office_edit_docx",
        json!({"path":"carta.docx",
        "replacements":[{"find":"cliente","replace":"señor Pérez & Cía"}],
        "append_paragraphs":["Atentamente","Bee <equipo>"]}),
    )
    .await
    .unwrap();
    assert_eq!(edited["path"], "carta_corregido.docx");
    assert_eq!(edited["original"], "carta.docx");
    assert_eq!(edited["replacements"][0]["count"], 2);
    assert_eq!(edited["paragraphs_added"], 2);
    assert_eq!(
        std::fs::read(dir.path().join("carta.docx")).unwrap(),
        before,
        "the original is never written"
    );

    let read = call(
        &tools,
        "office_read_docx",
        json!({"path":"carta_corregido.docx"}),
    )
    .await
    .unwrap();
    let text = read.to_string();
    assert!(
        text.contains("Estimado señor Pérez & Cía, gracias."),
        "{text}"
    );
    assert!(text.contains("El señor Pérez & Cía recibirá"), "{text}");
    assert!(
        text.contains("Atentamente") && text.contains("Bee <equipo>"),
        "{text}"
    );
    assert!(!text.contains("Estimado cliente"), "{text}");
}

#[tokio::test]
async fn edits_refuse_the_original_missing_text_and_paths_outside_the_root() {
    let dir = tempfile::tempdir().unwrap();
    let tools = tools(dir.path());
    call(
        &tools,
        "office_write_docx",
        json!({"path":"a.docx","paragraphs":[{"text":"hola"}]}),
    )
    .await
    .unwrap();
    let args = |extra: Value| {
        let mut base = json!({"path":"a.docx","replacements":[{"find":"hola","replace":"adiós"}]});
        base.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        base
    };
    let same = message(
        call(
            &tools,
            "office_edit_docx",
            args(json!({"output_path":"a.docx"})),
        )
        .await
        .unwrap_err(),
    );
    assert!(same.contains("cannot overwrite the original"), "{same}");
    let wrong_ext = message(
        call(
            &tools,
            "office_edit_docx",
            args(json!({"output_path":"b.txt"})),
        )
        .await
        .unwrap_err(),
    );
    assert!(wrong_ext.contains("must end with .docx"), "{wrong_ext}");
    assert!(
        call(
            &tools,
            "office_edit_docx",
            args(json!({"output_path":"../fuera.docx"}))
        )
        .await
        .is_err()
    );
    let none = message(
        call(
            &tools,
            "office_edit_docx",
            json!({"path":"a.docx","replacements":[{"find":"zzz","replace":"y"}]}),
        )
        .await
        .unwrap_err(),
    );
    assert!(none.contains("none of the texts"), "{none}");
    let empty = message(
        call(&tools, "office_edit_docx", json!({"path":"a.docx"}))
            .await
            .unwrap_err(),
    );
    assert!(empty.contains("replacements"), "{empty}");
    assert!(
        call(
            &tools,
            "office_edit_docx",
            json!({"path":"../a.docx","replacements":[{"find":"a","replace":"b"}]})
        )
        .await
        .is_err()
    );
    let not_docx = message(
        call(
            &tools,
            "office_edit_docx",
            json!({"path":"a.xlsx","replacements":[{"find":"a","replace":"b"}]}),
        )
        .await
        .unwrap_err(),
    );
    assert!(not_docx.contains("must end with .docx"), "{not_docx}");
}

#[tokio::test]
async fn excel_cells_change_and_the_rest_of_the_sheet_stays() {
    let dir = tempfile::tempdir().unwrap();
    let tools = tools(dir.path());
    call(&tools, "office_write_xlsx", json!({"path":"ventas.xlsx","sheets":[
        {"name":"Ventas","headers":["producto","precio"],"data":[{"producto":"café","precio":12000},{"producto":"té","precio":8000}]}]})).await.unwrap();

    let edited = call(
        &tools,
        "office_edit_xlsx",
        json!({"path":"ventas.xlsx","changes":[
        {"sheet":"Ventas","cell":"B2","value":99},
        {"sheet":"Ventas","cell":"A3","value":"=nota <b> & más"},
        {"sheet":"Ventas","cell":"D2","value":true},
        {"sheet":"Ventas","cell":"C3","formula":"=B2*2"},
        {"sheet":"Nada","cell":"A1","value":1},
        {"sheet":"Ventas","cell":"ZZZZ1","value":1}]}),
    )
    .await
    .unwrap();
    assert_eq!(edited["path"], "ventas_corregido.xlsx");
    assert_eq!(edited["cells_changed"], 4);
    assert_eq!(edited["skipped"].as_array().unwrap().len(), 2);

    let read = call(
        &tools,
        "office_read_xlsx",
        json!({"path":"ventas_corregido.xlsx"}),
    )
    .await
    .unwrap();
    let rows = read["data"]["Ventas"].as_array().unwrap();
    assert_eq!(rows[0]["precio"], 99, "{rows:?}");
    assert_eq!(rows[0]["producto"], "café", "untouched cells stay");
    assert_eq!(rows[1]["precio"], 8000);
    assert_eq!(
        rows[1]["producto"], "=nota <b> & más",
        "text is never a formula"
    );
    let original = call(&tools, "office_read_xlsx", json!({"path":"ventas.xlsx"}))
        .await
        .unwrap();
    assert_eq!(
        original["data"]["Ventas"][0]["precio"], 12000,
        "the original is untouched"
    );
}

#[tokio::test]
async fn powerpoint_text_changes_on_the_chosen_slide_and_optionally_in_the_notes() {
    let dir = tempfile::tempdir().unwrap();
    let tools = tools(dir.path());
    call(
        &tools,
        "office_write_pptx",
        json!({"path":"plan.pptx","slides":[
        {"title":"Plan 2027","content":"Ventas crecen 20%","notes":"Mencionar a Acme"},
        {"title":"Riesgos","content":"Ventas dependen de un cliente"}]}),
    )
    .await
    .unwrap();

    let only_first = call(
        &tools,
        "office_edit_pptx",
        json!({"path":"plan.pptx",
        "replacements":[{"find":"Ventas","replace":"Ingresos","slide":1}]}),
    )
    .await
    .unwrap();
    assert_eq!(only_first["replacements"][0]["count"], 1);
    let read = call(
        &tools,
        "office_read_pptx",
        json!({"path":"plan_corregido.pptx"}),
    )
    .await
    .unwrap();
    assert!(
        read["slides"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Ingresos crecen 20%")
    );
    assert!(
        read["slides"][1]["text"]
            .as_str()
            .unwrap()
            .contains("Ventas dependen"),
        "slide 2 is not touched"
    );

    let notes_only = message(
        call(
            &tools,
            "office_edit_pptx",
            json!({"path":"plan.pptx",
        "replacements":[{"find":"Acme","replace":"Beta"}]}),
        )
        .await
        .unwrap_err(),
    );
    assert!(notes_only.contains("none of the texts"), "{notes_only}");
    call(
        &tools,
        "office_edit_pptx",
        json!({"path":"plan.pptx","output_path":"notas.pptx","include_notes":true,
        "replacements":[{"find":"Acme","replace":"Beta"}]}),
    )
    .await
    .unwrap();
    let read = call(&tools, "office_read_pptx", json!({"path":"notas.pptx"}))
        .await
        .unwrap();
    assert_eq!(read["slides"][0]["notes"], "Mencionar a Beta");
}

#[tokio::test]
async fn a_long_pdf_is_returned_in_budgeted_chunks_with_a_place_to_continue() {
    let dir = tempfile::tempdir().unwrap();
    let tools = tools(dir.path());
    let content: String = (1..=400)
        .map(|n| {
            format!("Linea numero {n} de un documento largo para repartirlo en varias paginas.\n")
        })
        .collect();
    call(
        &tools,
        "office_write_pdf",
        json!({"path":"largo.pdf","content":content}),
    )
    .await
    .unwrap();
    let full = call(
        &tools,
        "office_read_pdf",
        json!({"path":"largo.pdf","max_chars":4000000}),
    )
    .await
    .unwrap();
    let total = full["total_pages"].as_u64().unwrap();
    assert!(
        total >= 3,
        "the fixture must span several pages, got {total}"
    );
    assert_eq!(full["truncated"], false);

    let first = call(
        &tools,
        "office_read_pdf",
        json!({"path":"largo.pdf","max_chars":1500}),
    )
    .await
    .unwrap();
    assert_eq!(first["truncated"], true);
    let next = first["next_page"].as_u64().unwrap();
    assert!(next >= 2 && next <= total);
    assert!(first["pages"].as_array().unwrap().len() < total as usize);

    let rest = call(
        &tools,
        "office_read_pdf",
        json!({"path":"largo.pdf","start_page":next,"max_chars":4000000}),
    )
    .await
    .unwrap();
    assert_eq!(rest["pages"][0]["number"].as_u64().unwrap(), next);
    assert_eq!(rest["truncated"], false);
}
