//! The model writes Markdown; each chat app reads its own dialect. This turns the Markdown of a
//! reply into what the channel renders: Telegram HTML, WhatsApp's `*bold*` / `_italic_`, Slack's
//! mrkdwn. Discord renders Markdown itself and is left alone.
//!
//! Hand-written and line based: fenced code is kept verbatim, headings become bold, bullets become
//! `•`, tables become plain rows, links keep their address, and anything it does not understand
//! is passed through as text (escaped where the dialect needs it).

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Dialect {
    /// Telegram `parse_mode: HTML`.
    Telegram,
    WhatsApp,
    Slack,
}

pub(crate) fn convert(markdown: &str, dialect: Dialect) -> String {
    let mut out: Vec<String> = vec![];
    let mut code: Option<Vec<&str>> = None;
    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            match code.take() {
                Some(body) => out.push(code_block(&body, dialect)),
                None => code = Some(vec![]),
            }
            continue;
        }
        if let Some(body) = code.as_mut() {
            body.push(line);
            continue;
        }
        out.push(block_line(line, dialect));
    }
    // A fence left open (a reply cut in pieces) still closes.
    if let Some(body) = code {
        out.push(code_block(&body, dialect));
    }
    collapse_blank_lines(&out.join("\n"))
}

fn code_block(body: &[&str], dialect: Dialect) -> String {
    let text = body.join("\n");
    match dialect {
        Dialect::Telegram => format!("<pre>{}</pre>", escape_html(&text)),
        Dialect::WhatsApp | Dialect::Slack => format!("```\n{text}\n```"),
    }
}

fn collapse_blank_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blanks = 0;
    for line in text.lines() {
        if line.trim().is_empty() {
            blanks += 1;
            if blanks > 1 {
                continue;
            }
        } else {
            blanks = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim().to_owned()
}

fn bold(inner: &str, dialect: Dialect) -> String {
    match dialect {
        Dialect::Telegram => format!("<b>{inner}</b>"),
        Dialect::WhatsApp | Dialect::Slack => format!("*{inner}*"),
    }
}

fn block_line(line: &str, dialect: Dialect) -> String {
    let trimmed = line.trim();
    // Horizontal rule.
    if trimmed.len() >= 3
        && trimmed
            .chars()
            .all(|c| matches!(c, '-' | '*' | '_') && c == trimmed.chars().next().unwrap_or(' '))
    {
        return String::new();
    }
    // Heading: bold.
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
        let title = inline(
            trimmed[hashes..].trim().trim_end_matches('#').trim(),
            dialect,
        );
        return bold(&title, dialect);
    }
    // Table: the separator row disappears, the others become `a · b · c`.
    if trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.len() > 1 {
        let cells: Vec<&str> = trimmed
            .trim_matches('|')
            .split('|')
            .map(str::trim)
            .collect();
        if cells
            .iter()
            .all(|c| c.chars().all(|ch| matches!(ch, '-' | ':' | ' ')))
        {
            return String::new();
        }
        let cells: Vec<String> = cells.iter().map(|c| inline(c, dialect)).collect();
        return cells.join(" · ");
    }
    // Quote.
    if let Some(rest) = trimmed.strip_prefix('>') {
        return format!("▎ {}", inline(rest.trim_start(), dialect));
    }
    // Bullet.
    let indent = line.len() - line.trim_start().len();
    for marker in ["* ", "- ", "+ "] {
        if let Some(rest) = trimmed.strip_prefix(marker) {
            return format!(
                "{}• {}",
                " ".repeat(indent.min(8)),
                inline(rest.trim(), dialect)
            );
        }
    }
    inline(line.trim_end(), dialect)
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn plain(text: &str, dialect: Dialect) -> String {
    match dialect {
        Dialect::Telegram => escape_html(text),
        _ => text.to_owned(),
    }
}

/// Spans inside a line: code, bold, strike, italic, links.
fn inline(text: &str, dialect: Dialect) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let mut literal = String::new();
    let flush = |literal: &mut String, out: &mut String| {
        if !literal.is_empty() {
            out.push_str(&plain(literal, dialect));
            literal.clear();
        }
    };
    while i < chars.len() {
        let c = chars[i];
        // `code`
        if c == '`'
            && let Some(end) = find(&chars, i + 1, "`")
            && end > i + 1
        {
            flush(&mut literal, &mut out);
            let body: String = chars[i + 1..end].iter().collect();
            out.push_str(&match dialect {
                Dialect::Telegram => format!("<code>{}</code>", escape_html(&body)),
                _ => format!("`{body}`"),
            });
            i = end + 1;
            continue;
        }
        // **bold** / __bold__
        if (c == '*' || c == '_')
            && chars.get(i + 1) == Some(&c)
            && let Some(end) = find(&chars, i + 2, &format!("{c}{c}"))
            && end > i + 2
        {
            flush(&mut literal, &mut out);
            let body: String = chars[i + 2..end].iter().collect();
            out.push_str(&bold(&inline(&body, dialect), dialect));
            i = end + 2;
            continue;
        }
        // ~~strike~~
        if c == '~'
            && chars.get(i + 1) == Some(&'~')
            && let Some(end) = find(&chars, i + 2, "~~")
            && end > i + 2
        {
            flush(&mut literal, &mut out);
            let body: String = chars[i + 2..end].iter().collect();
            let inner = inline(&body, dialect);
            out.push_str(&match dialect {
                Dialect::Telegram => format!("<s>{inner}</s>"),
                _ => format!("~{inner}~"),
            });
            i = end + 2;
            continue;
        }
        // *italic* / _italic_ (an underscore only at word edges, so snake_case stays whole)
        if (c == '*' || c == '_')
            && chars
                .get(i + 1)
                .is_some_and(|n| !n.is_whitespace() && *n != c)
            && (c == '*' || i == 0 || !chars[i - 1].is_alphanumeric())
            && let Some(end) = find(&chars, i + 1, &c.to_string())
            && end > i + 1
            && !chars[end - 1].is_whitespace()
            && (c == '*' || chars.get(end + 1).is_none_or(|n| !n.is_alphanumeric()))
        {
            flush(&mut literal, &mut out);
            let body: String = chars[i + 1..end].iter().collect();
            let inner = inline(&body, dialect);
            out.push_str(&match dialect {
                Dialect::Telegram => format!("<i>{inner}</i>"),
                _ => format!("_{inner}_"),
            });
            i = end + 1;
            continue;
        }
        // [text](url)
        if c == '['
            && let Some(close) = find(&chars, i + 1, "](")
            && let Some(end) = find(&chars, close + 2, ")")
        {
            let label: String = chars[i + 1..close].iter().collect();
            let url: String = chars[close + 2..end].iter().collect();
            if url.starts_with("http://")
                || url.starts_with("https://")
                || url.starts_with("mailto:")
            {
                flush(&mut literal, &mut out);
                out.push_str(&match dialect {
                    Dialect::Telegram => format!(
                        "<a href=\"{}\">{}</a>",
                        escape_html(&url).replace('"', "&quot;"),
                        inline(&label, dialect)
                    ),
                    _ if label.trim() == url.trim() => url,
                    _ => format!("{} ({url})", inline(&label, dialect)),
                });
                i = end + 1;
                continue;
            }
        }
        literal.push(c);
        i += 1;
    }
    flush(&mut literal, &mut out);
    out
}

/// The index where `pattern` next occurs at or after `from`.
fn find(chars: &[char], from: usize, pattern: &str) -> Option<usize> {
    let pattern: Vec<char> = pattern.chars().collect();
    (from..chars.len().saturating_sub(pattern.len() - 1))
        .find(|&i| chars[i..i + pattern.len()] == pattern[..])
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "### 1. Gestión\n* **Gmail:** buscar `correos` y [ver](https://a.com/x?a=1&b=2)\n---\nTexto con *énfasis* y snake_case_name.\n| a | b |\n|---|---|\n| 1 | 2 |\n```rust\nlet x = a < b;\n```";

    #[test]
    fn telegram_gets_html_with_everything_escaped() {
        let html = convert(SAMPLE, Dialect::Telegram);
        assert!(html.contains("<b>1. Gestión</b>"), "{html}");
        assert!(
            html.contains("• <b>Gmail:</b> buscar <code>correos</code>"),
            "{html}"
        );
        assert!(
            html.contains("<a href=\"https://a.com/x?a=1&amp;b=2\">ver</a>"),
            "{html}"
        );
        assert!(html.contains("<i>énfasis</i> y snake_case_name"), "{html}");
        assert!(
            html.contains("a · b") && html.contains("1 · 2") && !html.contains("---"),
            "{html}"
        );
        assert!(html.contains("<pre>let x = a &lt; b;</pre>"), "{html}");
        assert!(!html.contains('#') && !html.contains("**"), "{html}");
    }

    #[test]
    fn whatsapp_and_slack_get_star_bold_and_underscore_italic() {
        for dialect in [Dialect::WhatsApp, Dialect::Slack] {
            let text = convert(SAMPLE, dialect);
            assert!(text.contains("*1. Gestión*"), "{text}");
            assert!(
                text.contains("• *Gmail:* buscar `correos` y ver (https://a.com/x?a=1&b=2)"),
                "{text}"
            );
            assert!(text.contains("_énfasis_ y snake_case_name"), "{text}");
            assert!(text.contains("```\nlet x = a < b;\n```"), "{text}");
        }
    }

    #[test]
    fn an_unclosed_fence_closes_and_stray_markers_stay_text() {
        assert_eq!(convert("```\ncode", Dialect::Telegram), "<pre>code</pre>");
        assert_eq!(
            convert("2 * 3 = 6 y a_b", Dialect::WhatsApp),
            "2 * 3 = 6 y a_b"
        );
        assert_eq!(
            convert("1 < 2 & 3 > 2", Dialect::Telegram),
            "1 &lt; 2 &amp; 3 &gt; 2"
        );
    }
}
