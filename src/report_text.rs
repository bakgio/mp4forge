//! String escaping shared by machine-readable reports.

pub(crate) fn json_string(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('"');
    for ch in value.chars() {
        match ch {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            ch if ch.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(escaped, "\\u{:04x}", ch as u32);
            }
            ch => escaped.push(ch),
        }
    }
    escaped.push('"');
    escaped
}

// Quote strings that YAML readers can interpret as a scalar of another
// type or a document marker. This includes numeric-looking FourCCs.
pub(crate) fn reserved_yaml_string(value: &str) -> bool {
    if value.is_empty() || matches!(value, "-" | "---" | "..." | "~") || value.starts_with("- ") {
        return true;
    }
    if value.starts_with(['!', '&', '*', '|', '>', '%', '@', '`', '+']) {
        return true;
    }
    if value.starts_with(|ch: char| ch.is_ascii_digit() || matches!(ch, '-' | '.')) {
        return value.parse::<f64>().is_ok()
            || ["0x", "0o", "0b"]
                .iter()
                .any(|prefix| value.starts_with(prefix))
            || value.starts_with(|ch: char| ch.is_ascii_digit())
                && value.contains(['-', '_'])
                && value
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.'))
            || matches!(
                value.to_ascii_lowercase().as_str(),
                ".inf" | "-.inf" | ".nan"
            );
    }
    ["null", "true", "false", "yes", "no", "on", "off", "y", "n"]
        .iter()
        .any(|word| value.eq_ignore_ascii_case(word))
}

pub(crate) fn yaml_string(value: &str) -> String {
    yaml_scalar(value, true)
}

pub(crate) fn yaml_token(value: &str) -> String {
    yaml_scalar(value, false)
}

fn yaml_scalar(value: &str, spaces: bool) -> String {
    if value.contains(char::is_control) {
        return json_string(value);
    }
    if !reserved_yaml_string(value)
        && value.trim() == value
        && value.chars().all(|ch| {
            ch.is_ascii_alphanumeric()
                || matches!(ch, '.' | '-' | '_')
                || (spaces && matches!(ch, '/' | ' '))
        })
    {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "''"))
    }
}
