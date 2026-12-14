//! Turns the HTML of the specification's descriptions into plain text.

/// Tags that end a line.
const BLOCK_TAGS: &[&str] = &[
    "p",
    "br",
    "hr",
    "div",
    "li",
    "ul",
    "ol",
    "tr",
    "table",
    "pre",
    "blockquote",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
];

/// Tags that are dropped and leave no trace.
const INLINE_TAGS: &[&str] = &[
    "a", "b", "code", "em", "i", "img", "s", "small", "span", "strong", "sub", "sup", "tbody",
    "td", "th", "thead", "u",
];

/// Characters that take no space and only get in the way of matching text.
const INVISIBLE: &[char] = &['\u{200b}', '\u{200c}', '\u{200d}', '\u{2060}', '\u{feff}'];

/// Returns `html` as plain text: tags removed, entities decoded, one line per
/// paragraph, and no empty lines or stray spaces.
///
/// The specification writes its parameter descriptions as HTML fragments, and
/// as loose ones: paragraphs are opened and never closed. So a block tag, open
/// or closed, simply ends the line.
pub(super) fn plain_text(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find(['<', '&']) {
        text.push_str(&rest[..start]);
        rest = &rest[start..];
        if rest.starts_with('<') {
            match tag(rest) {
                Some((ends_line, len)) => {
                    if ends_line {
                        text.push('\n');
                    }
                    rest = &rest[len..];
                }
                None => {
                    text.push('<');
                    rest = &rest[1..];
                }
            }
        } else {
            match entity(rest) {
                Some((decoded, len)) => {
                    text.push(decoded);
                    rest = &rest[len..];
                }
                None => {
                    text.push('&');
                    rest = &rest[1..];
                }
            }
        }
    }
    text.push_str(rest);
    tidy(&text)
}

/// Reads the HTML tag at the start of `html`, which begins with `<`. Returns
/// whether the tag ends a line and its length in bytes, or `None` when the `<`
/// is plain text, as in `"<="` or `<your value>`.
fn tag(html: &str) -> Option<(bool, usize)> {
    let inner = &html[1..];
    let name_start = inner.strip_prefix('/').unwrap_or(inner);
    if !name_start.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    let end = inner.find('>')?;
    // A second `<` before the `>` means the first one was not a tag.
    if inner[..end].contains('<') {
        return None;
    }
    let name_end = name_start
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(name_start.len());
    let name = &name_start[..name_end];
    let is_one_of = |tags: &[&str]| tags.iter().any(|tag| tag.eq_ignore_ascii_case(name));
    let ends_line = is_one_of(BLOCK_TAGS);
    (ends_line || is_one_of(INLINE_TAGS)).then_some((ends_line, 1 + end + 1))
}

/// Decodes the character reference at the start of `html`, which begins with
/// `&`. Returns the character and the reference's length in bytes.
fn entity(html: &str) -> Option<(char, usize)> {
    let end = html.find(';').filter(|&end| end <= 10)?;
    let name = &html[1..end];
    let decoded = match name {
        "lt" => '<',
        "gt" => '>',
        "amp" => '&',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code)?
        }
    };
    Some((decoded, end + 1))
}

/// Trims every line, collapses runs of spaces, and drops empty lines.
fn tidy(text: &str) -> String {
    let mut tidy = String::with_capacity(text.len());
    for line in text.lines() {
        let mut words = line
            .split(|c: char| c.is_whitespace() || INVISIBLE.contains(&c))
            .filter(|word| !word.is_empty());
        let Some(first) = words.next() else { continue };
        if !tidy.is_empty() {
            tidy.push('\n');
        }
        tidy.push_str(first);
        for word in words {
            tidy.push(' ');
            tidy.push_str(word);
        }
    }
    tidy
}

#[cfg(test)]
mod tests {
    use super::plain_text;

    #[test]
    fn block_tags_end_the_line_and_inline_tags_vanish() {
        let html = "<p><em>parsing depth</em><p>optional field<p><strong>default value: \
                    <code>10</code></strong></p><br>max value: <code>200</code>";
        assert_eq!(
            plain_text(html),
            "parsing depth\noptional field\ndefault value: 10\nmax value: 200"
        );
    }

    #[test]
    fn a_link_keeps_its_text_and_loses_its_address() {
        let html =
            r#"see the <a href="https://example.com/pricing" target="_blank">Pricing</a> page"#;
        assert_eq!(plain_text(html), "see the Pricing page");
    }

    #[test]
    fn entities_are_decoded_after_the_tags_are_removed() {
        let html = "<code>&lt;</code>, <code>&lt;=</code>, <code>&lt;&gt;</code>&nbsp;and <code>&amp;</code> &#39;x&#x27;";
        assert_eq!(plain_text(html), "<, <=, <> and & 'x'");
    }

    #[test]
    fn a_bare_angle_bracket_or_ampersand_is_kept() {
        assert_eq!(
            plain_text(r#"["cpc","<",0.5] & more"#),
            r#"["cpc","<",0.5] & more"#
        );
        assert_eq!(
            plain_text("i < n; a <= b; <your value>"),
            "i < n; a <= b; <your value>"
        );
    }

    #[test]
    fn spaces_are_collapsed_and_invisible_characters_removed() {
        let html = "\u{200c}\u{200c}\n  Live SERP   provides\u{a0}data\t now  \n\n\n second line ";
        assert_eq!(plain_text(html), "Live SERP provides data now\nsecond line");
    }

    #[test]
    fn plain_text_passes_through() {
        assert_eq!(plain_text("optional field"), "optional field");
        assert_eq!(plain_text(""), "");
    }
}
