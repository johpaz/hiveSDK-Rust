//! What a model does badly in its head: arithmetic (`calculate`), totals over tables (`fs_query_table`) and
//! joining pieces of files (`fs_extract_text`). All with exact decimals and without model calls.
//!
//! What cannot be read with certainty is said in the result (`notes`), never skipped in silence.
use hive_agent_core::{provider::CancellationToken, tools::NativeTools};
use rust_decimal::{Decimal, RoundingStrategy};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    str::FromStr,
};

pub(crate) const CALCULATE: &str = "calculate";
pub(crate) const TABLE: &str = "fs_query_table";
pub(crate) const EXTRACT: &str = "fs_extract_text";
/// Bytes of one text file.
pub(crate) const MAX_READ: usize = 16 * 1024 * 1024;
const MAX_FILES: usize = 200;
const MAX_ROWS: usize = 500_000;
const SHOWN_ROWS: usize = 50;
const MAX_SHOWN_ROWS: usize = 200;
const MAX_JOINED: usize = 20_000;
const MAX_DEPTH: usize = 64;

type Said<T> = std::result::Result<T, String>;

pub(crate) fn calculate_tool() -> Value {
    json!({"name":CALCULATE,"description":"Calcula con exactitud. Úsala para cualquier suma, resta, producto, división, porcentaje o media en lugar de hacerla de cabeza. Operadores + - * / ( ) y % como porcentaje; funciones sum, avg, min, max, count, abs y round(x, decimales). Punto decimal y sin separador de miles.",
        "parameters":{"type":"object","additionalProperties":false,"required":["expressions"],"properties":{
            "expressions":{"type":"array","minItems":1,"maxItems":50,"items":{"type":"string","minLength":1,"maxLength":4000},
                "description":"Por ejemplo: «sum(12.5, 7, 3.25)», «round(1200 * 21%, 2)»"}}},
        "allow_repeated_results":false})
}

pub(crate) fn file_tools() -> [Value; 2] {
    let files = json!({"type":"array","minItems":1,"maxItems":MAX_FILES,"items":{"type":"string","minLength":1,"maxLength":1024},
        "description":"Rutas relativas a la carpeta de trabajo; admite patrones como «ventas/*.csv»"});
    let columns = |about: &str| json!({"type":"array","maxItems":16,"items":{"type":"string","minLength":1,"maxLength":200},"description":about});
    [
        json!({"name":TABLE,"description":"Lee una o varias tablas (CSV, TSV, Excel o JSON) juntas y devuelve el resultado exacto: filtra filas, quita repetidas, agrupa, suma, cuenta y saca medias. Úsala en vez de leer el archivo y sumar tú. El orden es: where, después unique_by y después los totales. Sin totals devuelve las filas.",
            "parameters":{"type":"object","additionalProperties":false,"required":["files"],"properties":{
                "files":files,
                "sheet":{"type":"string","maxLength":31,"description":"Hoja de Excel; por defecto, la primera"},
                "where":{"type":"array","maxItems":16,"description":"Condiciones que debe cumplir la fila, todas","items":{"type":"object","additionalProperties":false,"required":["column","op"],"properties":{
                    "column":{"type":"string","minLength":1,"maxLength":200},
                    "op":{"type":"string","enum":["eq","ne","gt","gte","lt","lte","contains","empty","not_empty"]},
                    "value":{"type":"string","maxLength":1000}}}},
                "unique_by":columns("Columnas que identifican una fila: de las repetidas cuenta solo la primera"),
                "group_by":columns("Columnas por las que agrupar los totales"),
                "totals":{"type":"array","maxItems":16,"items":{"type":"object","additionalProperties":false,"required":["op"],"properties":{
                    "op":{"type":"string","enum":["sum","count","avg","min","max"]},
                    "column":{"type":"string","maxLength":200,"description":"Columna de números; no hace falta en count"}}}},
                "decimal":{"type":"string","enum":[".",","],"description":"Separador decimal, solo si el resultado avisa de que es dudoso"},
                "sort_by":{"type":"string","maxLength":200,"description":"Columna del resultado, por ejemplo «sum(importe)»"},
                "descending":{"type":"boolean"},
                "limit":{"type":"integer","minimum":1,"maximum":MAX_SHOWN_ROWS}}},
            "allow_repeated_results":false}),
        json!({"name":EXTRACT,"description":"Saca de varios archivos de texto lo que coincide con una expresión regular y lo une en el orden de files, sin errores de copia. Úsala siempre que la respuesta se forme con partes de varios archivos (códigos, letras, fechas, líneas), aunque ya los hayas leído.",
            "parameters":{"type":"object","additionalProperties":false,"required":["files","pattern"],"properties":{
                "files":files,
                "pattern":{"type":"string","minLength":1,"maxLength":1000,"description":"Con un paréntesis de captura se toma solo esa parte: «Código: (\\w+)»"},
                "separator":{"type":"string","maxLength":20,"description":"Texto entre las partes; por defecto, nada"}}},
            "allow_repeated_results":false}),
    ]
}

pub(crate) fn is_tool(name: &str) -> bool {
    matches!(name, TABLE | EXTRACT)
}

// ---------------------------------------------------------------- calculate

pub(crate) fn calculate(arguments: &Value) -> Value {
    let mut ok = true;
    let results: Vec<Value> = arguments["expressions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|expression| match evaluate(expression) {
            Ok(value) => json!({"expression":expression,"result":plain(value)}),
            Err(error) => {
                ok = false;
                json!({"expression":expression,"error":error})
            }
        })
        .collect();
    let mut answer = json!({"ok":ok,"results":results});
    if !ok {
        answer["error"] = json!("alguna expresión no se pudo calcular");
    }
    answer
}

fn plain(value: Decimal) -> String {
    value.normalize().to_string()
}

fn evaluate(text: &str) -> Said<Decimal> {
    let mut parser = Parser {
        rest: text,
        depth: 0,
    };
    let value = parser.sum()?;
    parser.space();
    match parser.rest.chars().next() {
        None => Ok(value),
        Some(',') => {
            Err("coma inesperada: usa punto para los decimales y ningún separador de miles".into())
        }
        Some(other) => Err(format!("no entiendo «{other}»")),
    }
}

struct Parser<'a> {
    rest: &'a str,
    depth: usize,
}

const TOO_BIG: &str = "el número es demasiado grande";

impl Parser<'_> {
    fn space(&mut self) {
        self.rest = self.rest.trim_start();
    }
    fn eat(&mut self, options: &[char]) -> Option<char> {
        self.space();
        let next = self.rest.chars().next().filter(|c| options.contains(c))?;
        self.rest = &self.rest[next.len_utf8()..];
        Some(next)
    }
    fn sum(&mut self) -> Said<Decimal> {
        let mut value = self.product()?;
        while let Some(op) = self.eat(&['+', '-', '−']) {
            let other = self.product()?;
            let done = if op == '+' {
                value.checked_add(other)
            } else {
                value.checked_sub(other)
            };
            value = done.ok_or(TOO_BIG)?;
        }
        Ok(value)
    }
    fn product(&mut self) -> Said<Decimal> {
        let mut value = self.sign()?;
        while let Some(op) = self.eat(&['*', '×', '/', '÷']) {
            let other = self.sign()?;
            value = if matches!(op, '*' | '×') {
                value.checked_mul(other).ok_or(TOO_BIG)?
            } else if other.is_zero() {
                return Err("división entre cero".into());
            } else {
                value.checked_div(other).ok_or(TOO_BIG)?
            };
        }
        Ok(value)
    }
    fn sign(&mut self) -> Said<Decimal> {
        let mut negative = false;
        while let Some(sign) = self.eat(&['-', '−', '+']) {
            negative ^= sign != '+';
        }
        let mut value = self.atom()?;
        while self.eat(&['%']).is_some() {
            value = value.checked_div(Decimal::ONE_HUNDRED).ok_or(TOO_BIG)?;
        }
        Ok(if negative { -value } else { value })
    }
    fn nested<T>(&mut self, inner: impl FnOnce(&mut Self) -> Said<T>) -> Said<T> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("demasiados paréntesis".into());
        }
        let value = inner(self)?;
        self.depth -= 1;
        Ok(value)
    }
    fn atom(&mut self) -> Said<Decimal> {
        if self.eat(&['(']).is_some() {
            let value = self.nested(Self::sum)?;
            return self
                .eat(&[')'])
                .map(|_| value)
                .ok_or_else(|| "falta cerrar un paréntesis".into());
        }
        self.space();
        let end = self
            .rest
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(self.rest.len());
        if end > 0 {
            let (number, rest) = self.rest.split_at(end);
            self.rest = rest;
            return Decimal::from_str(number).map_err(|_| format!("«{number}» no es un número"));
        }
        let end = self
            .rest
            .find(|c: char| !c.is_alphabetic())
            .unwrap_or(self.rest.len());
        let (name, rest) = self.rest.split_at(end);
        if name.is_empty() {
            return Err(match self.rest.chars().next() {
                Some(other) => format!("no entiendo «{other}»"),
                None => "la expresión está incompleta".into(),
            });
        }
        let name = name.to_lowercase();
        self.rest = rest;
        if self.eat(&['(']).is_none() {
            return Err(format!(
                "no conozco «{name}»: escribe los números, no nombres"
            ));
        }
        let mut values = vec![];
        if self.eat(&[')']).is_none() {
            loop {
                values.push(self.nested(Self::sum)?);
                if self.eat(&[',', ';']).is_some() {
                    continue;
                }
                self.eat(&[')']).ok_or("falta cerrar un paréntesis")?;
                break;
            }
        }
        function(&name, &values)
    }
}

fn total(values: impl IntoIterator<Item = Decimal>) -> Said<Decimal> {
    values
        .into_iter()
        .try_fold(Decimal::ZERO, |sum, value| sum.checked_add(value))
        .ok_or_else(|| TOO_BIG.into())
}

fn mean(values: &[Decimal]) -> Said<Decimal> {
    total(values.iter().copied())?
        .checked_div(Decimal::from(values.len()))
        .ok_or_else(|| "no hay números con que hacer la media".into())
}

fn function(name: &str, values: &[Decimal]) -> Said<Decimal> {
    let empty = || format!("{name} necesita al menos un número");
    match (name, values) {
        ("sum" | "suma", _) => total(values.iter().copied()),
        ("count", _) => Ok(Decimal::from(values.len())),
        ("avg" | "average" | "mean" | "media" | "promedio", _) => mean(values),
        ("min", _) => values.iter().min().copied().ok_or_else(empty),
        ("max", _) => values.iter().max().copied().ok_or_else(empty),
        ("abs", [value]) => Ok(value.abs()),
        ("round", [value]) => {
            Ok(value.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero))
        }
        ("round", [value, places]) => {
            let places = u32::try_from(*places)
                .ok()
                .filter(|p| *p <= 20)
                .ok_or("round admite de 0 a 20 decimales")?;
            Ok(value.round_dp_with_strategy(places, RoundingStrategy::MidpointAwayFromZero))
        }
        ("abs" | "round", _) => Err(format!("{name} no lleva esa cantidad de números")),
        _ => Err(format!("no conozco la función «{name}»")),
    }
}

// ---------------------------------------------------------------- files

/// Runs one of the file tools. `tools` is confined to the agent's folder.
pub(crate) async fn execute(
    tools: &NativeTools,
    name: &str,
    arguments: Value,
    cancel: &CancellationToken,
) -> Value {
    let done = if name == EXTRACT {
        extract(tools, &arguments, cancel).await
    } else {
        query(tools, &arguments, cancel).await
    };
    done.unwrap_or_else(|error| json!({"ok":false,"error":error}))
}

async fn run(
    tools: &NativeTools,
    name: &str,
    arguments: Value,
    cancel: &CancellationToken,
) -> Said<Value> {
    tools
        .execute_tool(name, arguments, cancel)
        .await
        .map_err(|error| error.to_string())
}

/// The files asked for, in order and once each, with the patterns expanded.
async fn files(
    tools: &NativeTools,
    arguments: &Value,
    cancel: &CancellationToken,
) -> Said<Vec<String>> {
    let mut all: Vec<String> = vec![];
    for wanted in arguments["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if wanted.contains(['*', '?']) {
            let found = run(
                tools,
                "fs_glob",
                json!({"pattern":wanted.trim_start_matches("./"),"limit":1000}),
                cancel,
            )
            .await?;
            let mut names: Vec<String> = found["matches"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            if names.is_empty() {
                return Err(format!("ningún archivo coincide con «{wanted}»"));
            }
            if found["truncated"] == true {
                return Err(format!("«{wanted}» coincide con demasiados archivos"));
            }
            names.sort();
            all.extend(names);
        } else {
            all.push(wanted.to_owned());
        }
    }
    let mut seen = HashSet::new();
    all.retain(|name| seen.insert(name.clone()));
    if all.len() > MAX_FILES {
        return Err(format!(
            "son {} archivos y el máximo es {MAX_FILES}",
            all.len()
        ));
    }
    Ok(all)
}

async fn read_text(tools: &NativeTools, path: &str, cancel: &CancellationToken) -> Said<String> {
    let mut text = String::new();
    let mut offset = 0;
    loop {
        let part = run(
            tools,
            "fs_read",
            json!({"path":path,"offset":offset,"limit":10_000}),
            cancel,
        )
        .await
        .map_err(|error| format!("{path}: {error}"))?;
        text.push_str(part["content"].as_str().unwrap_or_default());
        let lines = part["lines"].as_u64().unwrap_or(0);
        offset += lines;
        if part["truncated"] != true {
            return Ok(text);
        }
        if lines < 10_000 {
            return Err(format!(
                "{path}: el archivo es demasiado grande para leerlo entero"
            ));
        }
    }
}

async fn extract(
    tools: &NativeTools,
    arguments: &Value,
    cancel: &CancellationToken,
) -> Said<Value> {
    let pattern = arguments["pattern"].as_str().unwrap_or_default();
    let pattern = regex::RegexBuilder::new(pattern)
        .multi_line(true)
        .build()
        .map_err(|_| "la expresión regular no es válida")?;
    let separator = arguments["separator"].as_str().unwrap_or_default();
    let (mut pieces, mut taken, mut without) = (vec![], vec![], vec![]);
    for path in files(tools, arguments, cancel).await? {
        let text = read_text(tools, &path, cancel).await?;
        let found: Vec<String> = pattern
            .captures_iter(&text)
            .filter_map(|found| found.get(1).or_else(|| found.get(0)))
            .map(|found| found.as_str().trim().to_owned())
            .collect();
        if found.is_empty() {
            without.push(path);
        } else {
            pieces.push(json!({"file":path,"found":found}));
            taken.extend(found);
        }
    }
    if taken.is_empty() {
        return Err(
            "ningún archivo tiene texto que coincida; mira uno con fs_read y ajusta la expresión"
                .into(),
        );
    }
    let joined = taken.join(separator);
    if joined.len() > MAX_JOINED {
        return Err("lo que coincide es demasiado largo: usa una expresión más precisa".into());
    }
    let mut answer = json!({"ok":true,"joined":joined,"count":taken.len(),"pieces":pieces});
    if !without.is_empty() {
        answer["files_without_match"] = json!(without);
    }
    Ok(answer)
}

// ---------------------------------------------------------------- tables

type Row = Map<String, Value>;

#[derive(Default)]
struct Table {
    columns: Vec<String>,
    /// Each row with the file it comes from.
    rows: Vec<(usize, Row)>,
}

fn show(cell: &Value) -> String {
    match cell {
        Value::String(text) => text.trim().to_owned(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// The records of a text with separators; quotes may hold separators, line breaks and doubled quotes.
fn records(text: &str, separator: char) -> Vec<Vec<String>> {
    let (mut all, mut record, mut cell) = (vec![], vec![], String::new());
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                cell.push('"');
            }
            '"' if quoted => quoted = false,
            '"' if cell.trim().is_empty() => {
                cell.clear();
                quoted = true;
            }
            '\r' if !quoted && chars.peek() == Some(&'\n') => {}
            '\n' if !quoted => {
                record.push(std::mem::take(&mut cell));
                all.push(std::mem::take(&mut record));
            }
            c if c == separator && !quoted => record.push(std::mem::take(&mut cell)),
            c => cell.push(c),
        }
    }
    if !cell.is_empty() || !record.is_empty() {
        record.push(cell);
        all.push(record);
    }
    all.retain(|record| record.iter().any(|cell| !cell.trim().is_empty()));
    all
}

fn separated(path: &str, text: &str) -> Said<(Vec<String>, Vec<Row>)> {
    let text = text.trim_start_matches('\u{feff}');
    let first = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default();
    let separator = [';', '\t', ',', '|']
        .into_iter()
        .max_by_key(|c| (first.matches(*c).count(), *c == ';'))
        .filter(|c| first.contains(*c))
        .unwrap_or(',');
    let mut all = records(text, separator).into_iter();
    let header: Vec<String> = all
        .next()
        .unwrap_or_default()
        .iter()
        .map(|cell| cell.trim().to_owned())
        .collect();
    let mut rows = vec![];
    for (index, record) in all.enumerate() {
        // More cells than headers: the values would land in the wrong column.
        if record.len() > header.len()
            && record[header.len()..]
                .iter()
                .any(|cell| !cell.trim().is_empty())
        {
            return Err(format!(
                "{path}: la fila {} tiene {} celdas y el encabezado {}; revisa el archivo",
                index + 2,
                record.len(),
                header.len()
            ));
        }
        rows.push(
            header
                .iter()
                .cloned()
                .zip(record.into_iter().map(Value::String))
                .collect(),
        );
    }
    Ok((header, rows))
}

async fn load(
    tools: &NativeTools,
    path: &str,
    sheet: Option<&str>,
    notes: &mut Vec<String>,
    cancel: &CancellationToken,
) -> Said<(Vec<String>, Vec<Row>)> {
    let kind = path
        .rsplit_once('.')
        .map(|(_, end)| end.to_lowercase())
        .unwrap_or_default();
    let objects = |list: &[Value]| -> Said<(Vec<String>, Vec<Row>)> {
        let mut columns: Vec<String> = vec![];
        let mut rows = vec![];
        for item in list {
            let row = item
                .as_object()
                .ok_or_else(|| format!("{path}: hace falta una lista de objetos"))?;
            for key in row
                .keys()
                .filter(|key| !columns.contains(key))
                .cloned()
                .collect::<Vec<_>>()
            {
                columns.push(key);
            }
            rows.push(row.clone());
        }
        Ok((columns, rows))
    };
    match kind.as_str() {
        "xlsx" | "xlsm" => {
            let mut arguments = json!({"path":path,"include_headers":true});
            if let Some(sheet) = sheet {
                arguments["sheet"] = json!(sheet);
            }
            let book = run(tools, "office_read_xlsx", arguments, cancel)
                .await
                .map_err(|error| format!("{path}: {error}"))?;
            let sheets: Vec<&str> = book["sheets"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let name = sheet
                .or_else(|| sheets.first().copied())
                .unwrap_or_default();
            if sheet.is_none() && sheets.len() > 1 {
                notes.push(format!(
                    "{path} tiene varias hojas ({}); se usó «{name}». Pide otra con sheet.",
                    sheets.join(", ")
                ));
            }
            objects(
                book["data"][name]
                    .as_array()
                    .ok_or_else(|| format!("{path}: no existe la hoja «{name}»"))?,
            )
        }
        "json" => {
            let value: Value = serde_json::from_str(&read_text(tools, path, cancel).await?)
                .map_err(|_| format!("{path}: no es un JSON válido"))?;
            objects(
                value
                    .as_array()
                    .ok_or_else(|| format!("{path}: hace falta una lista de objetos"))?,
            )
        }
        "xls" | "ods" | "pdf" | "docx" | "pptx" => {
            Err(format!("{path}: solo leo tablas CSV, TSV, XLSX o JSON"))
        }
        _ => separated(path, &read_text(tools, path, cancel).await?),
    }
}

/// The only column that is `wanted`, whatever the capitals and spaces around.
fn column(columns: &[String], wanted: &str) -> Said<String> {
    let wanted = wanted.trim();
    columns
        .iter()
        .find(|name| *name == wanted)
        .or_else(|| {
            columns
                .iter()
                .find(|name| name.trim().to_lowercase() == wanted.to_lowercase())
        })
        .cloned()
        .ok_or_else(|| {
            format!(
                "no hay columna «{wanted}». Columnas: {}",
                columns.join(", ")
            )
        })
}

/// The digits of an amount: without currency, percent sign or spaces. `None` if it is not an amount.
fn digits(text: &str) -> Option<String> {
    let text = text.trim();
    let (text, negative) = match text.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
        Some(inner) => (inner, true),
        None => (text, false),
    };
    let mut kept: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '$' | '€' | '£' | '¥' | '\'' | '\u{202f}'))
        .map(|c| if c == '−' { '-' } else { c })
        .collect();
    for code in ["EUR", "USD", "COP", "MXN", "GBP"] {
        kept = kept
            .trim_start_matches(code)
            .trim_end_matches(code)
            .to_owned();
    }
    let body = kept.trim_start_matches(['-', '+']);
    (body.chars().any(|c| c.is_ascii_digit())
        && body
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | ',')))
    .then(|| {
        if negative {
            format!("-{kept}")
        } else {
            kept.clone()
        }
    })
}

/// How the numbers of a column of a file are written.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Style {
    Decimal(char),
    /// Every separator is followed by three digits: 1.234 may be a thousand or one and a bit.
    Doubtful(char),
}

fn style(cells: &[String]) -> Style {
    let mut doubtful = None;
    let mut thousands = None;
    for cell in cells {
        match (cell.rfind('.'), cell.rfind(',')) {
            (Some(dot), Some(comma)) => return Style::Decimal(if dot > comma { '.' } else { ',' }),
            (None, None) => {}
            (dot, comma) => {
                let (mark, at) = dot
                    .map(|at| ('.', at))
                    .or(comma.map(|at| (',', at)))
                    .unwrap_or(('.', 0));
                if cell.matches(mark).count() > 1 {
                    thousands = Some(mark);
                } else if cell.len() - at - 1 != 3 || cell.trim_start_matches('-').starts_with("0")
                {
                    return Style::Decimal(mark);
                } else {
                    doubtful = Some(mark);
                }
            }
        }
    }
    match (thousands, doubtful) {
        (Some(mark), _) => Style::Decimal(if mark == '.' { ',' } else { '.' }),
        (None, Some(mark)) => Style::Doubtful(mark),
        (None, None) => Style::Decimal('.'),
    }
}

fn number(text: &str, decimal: char) -> Option<Decimal> {
    let thousands = if decimal == '.' { ',' } else { '.' };
    let (whole, part) = text
        .split_once(decimal)
        .map_or((text, None), |(whole, part)| (whole, Some(part)));
    if part.is_some_and(|part| part.contains(['.', ','])) {
        return None;
    }
    // Thousands go in threes; anything else is not the number it seems.
    let mut groups = whole.trim_start_matches(['-', '+']).split(thousands);
    let first = groups.next().unwrap_or_default();
    let rest: Vec<&str> = groups.collect();
    if !rest.is_empty()
        && (first.is_empty() || first.len() > 3 || rest.iter().any(|group| group.len() != 3))
    {
        return None;
    }
    Decimal::from_str(&match part {
        Some(part) => format!("{}.{part}", whole.replace(thousands, "")),
        None => whole.replace(thousands, ""),
    })
    .ok()
}

/// The numbers of a column, row by row: each file may write them its own way.
struct Numbers {
    by_file: HashMap<usize, char>,
}

impl Numbers {
    fn of(table: &Table, column: &str, forced: Option<char>, notes: &mut Vec<String>) -> Self {
        let mut cells: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        for (file, row) in &table.rows {
            if let Some(Value::String(text)) = row.get(column)
                && let Some(text) = digits(text)
            {
                cells.entry(*file).or_default().push(text);
            }
        }
        let styles: Vec<(usize, Style)> = cells
            .iter()
            .map(|(file, cells)| (*file, style(cells)))
            .collect();
        // A doubtful file is read like the others, if they agree.
        let mut known: Vec<char> = styles
            .iter()
            .filter_map(|(file, s)| match s {
                Style::Decimal(mark)
                    if cells[file].iter().any(|cell| cell.contains(['.', ','])) =>
                {
                    Some(*mark)
                }
                _ => None,
            })
            .collect();
        known.sort_unstable();
        known.dedup();
        let mut doubt = None;
        let by_file = styles
            .into_iter()
            .map(|(file, style)| {
                let mark = match (forced, style) {
                    (Some(mark), _) => mark,
                    (None, Style::Decimal(mark)) => mark,
                    (None, Style::Doubtful(mark)) => match known.as_slice() {
                        [one] => *one,
                        _ => {
                            doubt = Some(mark);
                            '.'
                        }
                    },
                };
                (file, mark)
            })
            .collect();
        if let Some(mark) = doubt {
            let (example, read) = if mark == '.' {
                ("1.234", "1,234 (uno y pico)")
            } else {
                ("1,234", "mil doscientos treinta y cuatro")
            };
            notes.push(format!("DUDOSO: en «{column}» no se sabe si {example} lleva decimales o miles; se leyó como {read}. Si no es así, repite con decimal=«,»."));
        }
        Self { by_file }
    }

    fn get(&self, file: usize, cell: Option<&Value>) -> Option<Decimal> {
        match cell? {
            Value::Number(number) => {
                let text = number.to_string();
                Decimal::from_str(&text)
                    .or_else(|_| Decimal::from_scientific(&text))
                    .ok()
            }
            Value::String(text) => number(
                &digits(text)?,
                self.by_file.get(&file).copied().unwrap_or('.'),
            ),
            _ => None,
        }
    }
}

fn cells(row: &Row, columns: &[String]) -> Vec<String> {
    columns
        .iter()
        .map(|name| row.get(name).map(show).unwrap_or_default())
        .collect()
}

async fn query(tools: &NativeTools, arguments: &Value, cancel: &CancellationToken) -> Said<Value> {
    let mut notes: Vec<String> = vec![];
    let paths = files(tools, arguments, cancel).await?;
    let mut table = Table::default();
    let mut first_columns: Vec<String> = vec![];
    for (index, path) in paths.iter().enumerate() {
        let (columns, rows) =
            load(tools, path, arguments["sheet"].as_str(), &mut notes, cancel).await?;
        if index == 0 {
            first_columns.clone_from(&columns);
        } else {
            let missing: Vec<&str> = first_columns
                .iter()
                .filter(|c| !columns.contains(c))
                .map(String::as_str)
                .collect();
            if !missing.is_empty() {
                notes.push(format!(
                    "{path} no tiene las columnas {} de {}",
                    missing.join(", "),
                    paths[0]
                ));
            }
        }
        for name in columns {
            if !table.columns.contains(&name) {
                table.columns.push(name);
            }
        }
        table.rows.extend(rows.into_iter().map(|row| (index, row)));
        if table.rows.len() > MAX_ROWS {
            return Err(format!("hay más de {MAX_ROWS} filas"));
        }
    }
    let arguments = arguments.clone();
    tokio::task::spawn_blocking(move || compute(table, &arguments, notes, paths.len()))
        .await
        .map_err(|_| "no se pudo calcular".to_owned())?
}

fn compute(
    mut table: Table,
    arguments: &Value,
    mut notes: Vec<String>,
    files: usize,
) -> Said<Value> {
    let list = |field: &str| -> Said<Vec<String>> {
        arguments[field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|name| column(&table.columns, name))
            .collect()
    };
    let (unique, group) = (list("unique_by")?, list("group_by")?);
    let forced = arguments["decimal"]
        .as_str()
        .and_then(|mark| mark.chars().next());
    let read = table.rows.len();

    // The numbers of each column that needs them, read from every row before any goes away.
    let mut numbers: HashMap<String, Numbers> = HashMap::new();
    let mut totals: Vec<(String, Option<String>, String)> = vec![];
    for wanted in arguments["totals"].as_array().into_iter().flatten() {
        let op = wanted["op"].as_str().unwrap_or_default().to_owned();
        let name = match wanted["column"]
            .as_str()
            .filter(|name| !name.trim().is_empty())
        {
            Some(name) => Some(column(&table.columns, name)?),
            None if op == "count" => None,
            None => return Err(format!("{op} necesita column")),
        };
        if op != "count"
            && let Some(name) = &name
            && !numbers.contains_key(name)
        {
            numbers.insert(name.clone(), Numbers::of(&table, name, forced, &mut notes));
        }
        let title = name
            .as_ref()
            .map_or(op.clone(), |name| format!("{op}({name})"));
        totals.push((op, name, title));
    }
    if totals.is_empty() && !group.is_empty() {
        totals.push(("count".into(), None, "count".into()));
    }

    // Two rows with the same identity and other data: the person must know that one was left out.
    if !unique.is_empty() {
        let mut seen: HashMap<Vec<String>, Vec<String>> = HashMap::new();
        let mut differ: Vec<String> = vec![];
        for (_, row) in &table.rows {
            let key = cells(row, &unique);
            let all = cells(row, &table.columns);
            match seen.get(&key) {
                Some(before) if *before != all => {
                    let key = key.join(" / ");
                    if !differ.contains(&key) {
                        differ.push(key);
                    }
                }
                Some(_) => {}
                None => {
                    seen.insert(key, all);
                }
            }
        }
        if !differ.is_empty() {
            notes.push(format!(
                "{} valores de {} se repiten con datos distintos ({}{}); de los que cumplen where cuenta la primera fila",
                differ.len(),
                unique.join(" + "),
                differ.iter().take(5).cloned().collect::<Vec<_>>().join(", "),
                if differ.len() > 5 { "…" } else { "" }
            ));
        }
    }

    for condition in arguments["where"].as_array().into_iter().flatten() {
        let name = column(
            &table.columns,
            condition["column"].as_str().unwrap_or_default(),
        )?;
        let op = condition["op"].as_str().unwrap_or_default();
        let value = condition["value"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let orders = matches!(op, "gt" | "gte" | "lt" | "lte");
        if orders && value.is_empty() {
            return Err(format!("{op} necesita value"));
        }
        let limit = digits(&value).and_then(|text| {
            number(
                &text,
                match style(std::slice::from_ref(&text)) {
                    Style::Decimal(mark) => mark,
                    Style::Doubtful(_) => '.',
                },
            )
        });
        let amounts = limit
            .is_some()
            .then(|| Numbers::of(&table, &name, forced, &mut notes));
        table.rows.retain(|(file, row)| {
            let cell = row.get(&name);
            let text = cell.map(show).unwrap_or_default().to_lowercase();
            let both = amounts
                .as_ref()
                .and_then(|amounts| amounts.get(*file, cell))
                .zip(limit);
            let same = text == value || both.is_some_and(|(cell, limit)| cell == limit);
            // Without numbers, text order: right for ISO dates.
            let order = both.map_or_else(|| text.cmp(&value), |(cell, limit)| cell.cmp(&limit));
            match op {
                "eq" => same,
                "ne" => !same,
                "contains" => text.contains(&value),
                "empty" => text.is_empty(),
                "not_empty" => !text.is_empty(),
                _ if text.is_empty() => false,
                "gt" => order.is_gt(),
                "gte" => order.is_ge(),
                "lt" => order.is_lt(),
                _ => order.is_le(),
            }
        });
    }
    let matching = table.rows.len();
    if !unique.is_empty() {
        let mut seen = HashSet::new();
        table
            .rows
            .retain(|(_, row)| seen.insert(cells(row, &unique)));
    }
    let used = table.rows.len();

    let mut result: Vec<Row> = vec![];
    if totals.is_empty() {
        result.extend(table.rows.into_iter().map(|(_, row)| row));
    } else {
        // Groups in the order in which they appear.
        let mut order: Vec<Vec<String>> = vec![];
        let mut groups: HashMap<Vec<String>, Vec<usize>> = HashMap::new();
        for (index, (_, row)) in table.rows.iter().enumerate() {
            let key = cells(row, &group);
            groups
                .entry(key.clone())
                .or_insert_with(|| {
                    order.push(key);
                    vec![]
                })
                .push(index);
        }
        if group.is_empty() && order.is_empty() {
            order.push(vec![]);
        }
        let mut unread: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for key in order {
            let members = groups.remove(&key).unwrap_or_default();
            let mut row: Row = group
                .iter()
                .cloned()
                .zip(key.into_iter().map(Value::String))
                .collect();
            for (op, name, title) in &totals {
                let Some(name) = name.as_ref().filter(|_| op != "count") else {
                    let count = members
                        .iter()
                        .filter(|i| {
                            name.as_ref().is_none_or(|name| {
                                !cells(&table.rows[**i].1, std::slice::from_ref(name))[0].is_empty()
                            })
                        })
                        .count();
                    row.insert(title.clone(), json!(count));
                    continue;
                };
                let mut values = vec![];
                for index in &members {
                    let (file, cells) = &table.rows[*index];
                    match numbers[name].get(*file, cells.get(name)) {
                        Some(value) => values.push(value),
                        None => {
                            let cell = cells.get(name).map(show).unwrap_or_default();
                            unread.entry(title).or_default().push(if cell.is_empty() {
                                "(vacía)".into()
                            } else {
                                cell
                            });
                        }
                    }
                }
                let value = match op.as_str() {
                    "sum" => Some(total(values)?),
                    "avg" if !values.is_empty() => Some(mean(&values)?.round_dp(10)),
                    "min" => values.iter().min().copied(),
                    "max" => values.iter().max().copied(),
                    _ => None,
                };
                row.insert(title.clone(), value.map_or(Value::Null, amount));
            }
            result.push(row);
        }
        for (title, cells) in unread {
            let some: Vec<String> = cells
                .iter()
                .take(5)
                .map(|cell| format!("«{}»", cell.chars().take(40).collect::<String>()))
                .collect();
            notes.push(format!(
                "ATENCIÓN: {title} no incluye {} celdas que no son números: {}",
                cells.len(),
                some.join(", ")
            ));
        }
    }

    if let Some(by) = arguments["sort_by"]
        .as_str()
        .filter(|by| !by.trim().is_empty())
    {
        let columns: Vec<String> = if totals.is_empty() {
            table.columns.clone()
        } else {
            group
                .iter()
                .cloned()
                .chain(totals.iter().map(|total| total.2.clone()))
                .collect()
        };
        let by = column(&columns, by)?;
        let view = Table {
            columns: vec![],
            rows: result.iter().map(|row| (0, row.clone())).collect(),
        };
        let amounts = Numbers::of(&view, &by, forced, &mut vec![]);
        result.sort_by_cached_key(|row| {
            (
                amounts.get(0, row.get(&by)),
                row.get(&by).map(show).unwrap_or_default(),
            )
        });
        if arguments["descending"] == true {
            result.reverse();
        }
    }
    let count = result.len();
    let limit = arguments["limit"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(SHOWN_ROWS)
        .min(MAX_SHOWN_ROWS);
    // Totals are not cut unless asked: a missing group would look like one that does not exist.
    let limit = if totals.is_empty() || !arguments["limit"].is_null() {
        limit
    } else {
        MAX_SHOWN_ROWS
    };
    result.truncate(limit);
    if count > limit {
        notes.push(format!("se muestran {limit} de {count} filas"));
    }
    let mut answer = json!({"ok":true,"exact":"Calculado sobre los archivos completos: úsalo tal cual, no hace falta volver a leerlos ni sumar otra vez.","rows":result,"row_count":count,
        "counted":{"files":files,"rows_read":read,"rows_matching":matching,"duplicates_removed":matching - used,"rows_used":used}});
    if !notes.is_empty() {
        answer["notes"] = json!(notes);
    }
    Ok(answer)
}

/// A JSON number when it says exactly the same; the digits as text when it would not.
fn amount(value: Decimal) -> Value {
    let text = plain(value);
    serde_json::from_str::<Value>(&text)
        .ok()
        .filter(|number| Decimal::from_str(&number.to_string()).is_ok_and(|same| same == value))
        .unwrap_or(Value::String(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(expression: &str) -> Said<String> {
        evaluate(expression).map(plain)
    }

    #[test]
    fn arithmetic_is_exact_and_what_is_not_understood_is_an_error() {
        for (expression, expected) in [
            ("0.1 + 0.2", "0.3"),
            ("2 + 3 * (4 - 1) / 2", "6.5"),
            ("-3 - -2", "-1"),
            ("1200 * 21%", "252"),
            ("sum(12.5, 7, 3.25)", "22.75"),
            ("round(2.345, 2)", "2.35"),
            ("round(avg(1, 2, 2), 3)", "1.667"),
            ("max(1, 3) - MIN(4; 2)", "1"),
            ("count(5, 5, 5)", "3"),
        ] {
            assert_eq!(result(expression).as_deref(), Ok(expected), "{expression}");
        }
        for wrong in [
            "1/0",
            "1.234,56 + 1",
            "2 +",
            "(1",
            "total * 2",
            "raiz(4)",
            "1.2.3",
            "2 3",
            &"(".repeat(500),
            "avg()",
        ] {
            assert!(result(wrong).is_err(), "{wrong}");
        }
        assert!(result("99999999999999999999999999 * 99999999999999").is_err());
        assert_eq!(calculate(&json!({"expressions":["1+1","x"]}))["ok"], false);
    }

    #[test]
    fn amounts_are_read_as_their_column_writes_them() {
        let read = |cells: &[&str]| -> Vec<Option<String>> {
            let digits: Vec<String> = cells.iter().filter_map(|cell| digits(cell)).collect();
            let Style::Decimal(mark) = style(&digits) else {
                return vec![];
            };
            digits
                .iter()
                .map(|text| number(text, mark).map(plain))
                .collect()
        };
        let some = |list: &[&str]| {
            list.iter()
                .map(|text| Some((*text).to_owned()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            read(&["1.234,50 €", "12", "3,5"]),
            some(&["1234.5", "12", "3.5"])
        );
        assert_eq!(read(&["$1,234.50", "1,000"]), some(&["1234.5", "1000"]));
        assert_eq!(read(&["1.234.567", "1.234"]), some(&["1234567", "1234"]));
        assert_eq!(read(&["(40.25)", "0.125"]), some(&["-40.25", "0.125"]));
        assert_eq!(style(&["1.234".into()]), Style::Doubtful('.'));
        assert_eq!(digits("12 cajas"), None);
        assert_eq!(number("12,34.5", '.'), None);
    }

    fn folder(files: &[(&str, &str)]) -> (tempfile::TempDir, NativeTools) {
        let folder = tempfile::tempdir().unwrap();
        for (name, text) in files {
            std::fs::write(folder.path().join(name), text).unwrap();
        }
        let tools = NativeTools::from_json(
            json!({"root":folder.path(),"max_read_bytes":MAX_READ,"office":{}}),
        )
        .unwrap();
        (folder, tools)
    }
    async fn ask(tools: &NativeTools, name: &str, arguments: Value) -> Value {
        execute(tools, name, arguments, &CancellationToken::new()).await
    }

    #[tokio::test]
    async fn several_tables_are_filtered_without_repeats_and_totalled_by_group() {
        let (_folder, tools) = folder(&[
            (
                "a.csv",
                "id;zona;importe;estado\n1;Norte;10,50;pagado\n2;Sur;5,25;cancelado\n3;Norte;1.000,10;Pagado\n",
            ),
            (
                "b.csv",
                "id,zona,importe,estado\n1,Norte,10.50,pagado\n4,\"Sur, bajo\",7.25,pagado\n5,Norte,pendiente,pagado\n",
            ),
        ]);
        let answer = ask(&tools, TABLE, json!({"files":["*.csv"],"where":[{"column":"Estado","op":"eq","value":"pagado"}],
            "unique_by":["id"],"group_by":["zona"],"totals":[{"op":"sum","column":"importe"},{"op":"count"}],"sort_by":"sum(importe)"})).await;
        assert_eq!(
            answer["rows"],
            json!([{"zona":"Sur, bajo","sum(importe)":7.25,"count":1},{"zona":"Norte","sum(importe)":1010.6,"count":3}]),
            "{answer}"
        );
        assert_eq!(
            answer["counted"],
            json!({"files":2,"rows_read":6,"rows_matching":5,"duplicates_removed":1,"rows_used":4})
        );
        let notes = answer["notes"].to_string();
        // The cell that is not a number, and the order written in two ways.
        assert!(
            notes.contains("«pendiente»") && notes.contains("datos distintos (1)"),
            "{notes}"
        );
    }

    #[tokio::test]
    async fn doubts_and_mistakes_are_said_and_nothing_outside_the_folder_is_read() {
        let (_folder, tools) = folder(&[
            ("a.csv", "k;n\nx;1.234\ny;2.500\n"),
            ("roto.csv", "a,b\n1,2,3\n"),
            (
                "l.json",
                "[{\"k\":\"x\",\"n\":0.1},{\"k\":\"x\",\"n\":0.2}]",
            ),
        ]);
        let sum = |extra: Value| {
            let mut arguments = json!({"files":["a.csv"],"totals":[{"op":"sum","column":"n"}]});
            arguments
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            arguments
        };
        let doubtful = ask(&tools, TABLE, sum(json!({}))).await;
        assert!(
            doubtful["notes"][0].as_str().unwrap().starts_with("DUDOSO"),
            "{doubtful}"
        );
        assert_eq!(doubtful["rows"][0]["sum(n)"], 3.734);
        let sure = ask(&tools, TABLE, sum(json!({"decimal":","}))).await;
        assert_eq!(
            (&sure["rows"][0]["sum(n)"], &sure["notes"]),
            (&json!(3734), &Value::Null)
        );
        assert_eq!(
            ask(&tools, TABLE, sum(json!({"files":["l.json"]}))).await["rows"][0]["sum(n)"],
            0.3
        );
        let error = |answer: Value| answer["error"].as_str().unwrap_or_default().to_owned();
        assert!(
            error(ask(&tools, TABLE, sum(json!({"group_by":["zona"]}))).await)
                .contains("Columnas: k, n")
        );
        assert!(
            error(ask(&tools, TABLE, json!({"files":["roto.csv"]})).await)
                .contains("fila 2 tiene 3 celdas")
        );
        assert!(!error(ask(&tools, TABLE, json!({"files":["../a.csv"]})).await).is_empty());
        assert!(
            error(ask(&tools, TABLE, json!({"files":["*.txt"]})).await).contains("ningún archivo")
        );
        // Greater and lower also for dates.
        let (_folder, tools) = folder(&[("f.csv", "dia,n\n2026-01-31,1\n2026-02-01,2\n")]);
        let later = ask(
            &tools,
            TABLE,
            json!({"files":["f.csv"],"where":[{"column":"dia","op":"gte","value":"2026-02-01"}]}),
        )
        .await;
        assert_eq!(later["rows"], json!([{"dia":"2026-02-01","n":"2"}]));
    }

    #[tokio::test]
    async fn an_excel_is_read_and_pieces_are_joined_in_the_order_given() {
        let (_folder, tools) = folder(&[
            ("b.txt", "Letra 1: Q\nsigue"),
            ("a.txt", "Letra 2: R"),
            ("c.txt", "nada"),
        ]);
        let sheets = json!({"path":"v.xlsx","sheets":[{"name":"V","data":[{"r":"E","n":1.1},{"r":"E","n":2.2}]},{"name":"Otra","data":[{"r":"E","n":9}]}]});
        tools
            .execute_tool("office_write_xlsx", sheets, &CancellationToken::new())
            .await
            .unwrap();
        let answer = ask(
            &tools,
            TABLE,
            json!({"files":["v.xlsx"],"group_by":["r"],"totals":[{"op":"sum","column":"n"}]}),
        )
        .await;
        assert_eq!(answer["rows"], json!([{"r":"E","sum(n)":3.3}]));
        assert!(
            answer["notes"][0]
                .as_str()
                .unwrap()
                .contains("varias hojas")
        );
        let joined = ask(
            &tools,
            EXTRACT,
            json!({"files":["b.txt","a.txt","c.txt"],"pattern":"Letra \\d+: (\\w)"}),
        )
        .await;
        assert_eq!(
            (&joined["joined"], &joined["files_without_match"]),
            (&json!("QR"), &json!(["c.txt"]))
        );
        assert_eq!(
            ask(&tools, EXTRACT, json!({"files":["c.txt"],"pattern":"("})).await["ok"],
            false
        );
        assert_eq!(
            ask(&tools, EXTRACT, json!({"files":["c.txt"],"pattern":"zzz"})).await["ok"],
            false
        );
    }
}
