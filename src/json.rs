//! JSON, written only.

pub enum Json {
    Null,
    Bool(bool),
    Text(String),
    List(Vec<Json>),
    Object(Vec<(&'static str, Json)>),
}

impl From<&str> for Json {
    fn from(text: &str) -> Self {
        Json::Text(text.into())
    }
}

impl From<String> for Json {
    fn from(text: String) -> Self {
        Json::Text(text)
    }
}

impl From<bool> for Json {
    fn from(value: bool) -> Self {
        Json::Bool(value)
    }
}

impl From<&std::path::Path> for Json {
    fn from(path: &std::path::Path) -> Self {
        Json::Text(path.to_string_lossy().into_owned())
    }
}

impl<T: Into<Json>> From<Option<T>> for Json {
    fn from(value: Option<T>) -> Self {
        value.map_or(Json::Null, Into::into)
    }
}

impl<T: Into<Json>> From<Vec<T>> for Json {
    fn from(values: Vec<T>) -> Self {
        Json::List(values.into_iter().map(Into::into).collect())
    }
}

impl Json {
    pub fn print(&self) {
        use std::io::Write;
        let mut out = String::new();
        self.write(&mut out, 0);
        out.push('\n');
        let _ = std::io::stdout().write_all(out.as_bytes());
    }

    fn write(&self, out: &mut String, depth: usize) {
        let line = |out: &mut String, depth: usize| {
            out.push('\n');
            out.push_str(&"  ".repeat(depth));
        };
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Text(t) => text(out, t),
            Json::List(all) if all.is_empty() => out.push_str("[]"),
            Json::List(all) => {
                out.push('[');
                for (i, each) in all.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    line(out, depth + 1);
                    each.write(out, depth + 1);
                }
                line(out, depth);
                out.push(']');
            }
            Json::Object(all) => {
                out.push('{');
                for (i, (name, value)) in all.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    line(out, depth + 1);
                    text(out, name);
                    out.push_str(": ");
                    value.write(out, depth + 1);
                }
                line(out, depth);
                out.push('}');
            }
        }
    }
}

fn text(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c < ' ' || c == '\u{7f}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written() {
        let mut out = String::new();
        Json::Object(vec![("a", "q\"\\\n".into()), ("b", Json::List(vec![])), ("d", None::<bool>.into())]).write(&mut out, 0);
        assert_eq!(out, "{\n  \"a\": \"q\\\"\\\\\\u000a\",\n  \"b\": [],\n  \"d\": null\n}");
    }
}
