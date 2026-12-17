//! Data binding: `{{ path }}` placeholders, dot paths and truthiness.

use serde_json::Value;

/// Where placeholders look values up: the current record, and inside table
/// rows also the row (`data`), its 1-based `$index` and `$root.path`.
#[derive(Debug, Clone, Copy)]
pub(super) struct Scope<'a> {
    pub data: &'a Value,
    pub root: &'a Value,
    pub index: Option<usize>,
}

/// A value found by [`Scope::resolve`].
enum Found<'a> {
    Value(&'a Value),
    Index(usize),
    Missing,
}

impl<'a> Scope<'a> {
    pub fn record(record: &'a Value) -> Self {
        Self {
            data: record,
            root: record,
            index: None,
        }
    }

    pub fn row(row: &'a Value, root: &'a Value, index: usize) -> Self {
        Self {
            data: row,
            root,
            index: Some(index),
        }
    }

    fn resolve(&self, path: &str) -> Found<'a> {
        let path = path.trim();
        if path == "$index" {
            return self.index.map_or(Found::Missing, Found::Index);
        }
        if path == "$root" {
            return Found::Value(self.root);
        }
        let (start, path) = match path.strip_prefix("$root.") {
            Some(rest) => (self.root, rest),
            None => (self.data, path),
        };
        lookup(start, path).map_or(Found::Missing, Found::Value)
    }

    /// Text of the value at `path`; "" when missing or not a scalar.
    pub fn text(&self, path: &str) -> String {
        match self.resolve(path) {
            Found::Value(value) => to_text(value),
            Found::Index(index) => index.to_string(),
            Found::Missing => String::new(),
        }
    }

    /// Whether the value at `path` counts as true: a non-empty string or
    /// array, `true`, a non-zero number, or an object.
    pub fn truthy(&self, path: &str) -> bool {
        match self.resolve(path) {
            Found::Value(value) => match value {
                Value::Null => false,
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
                Value::String(s) => !s.is_empty(),
                Value::Array(a) => !a.is_empty(),
                Value::Object(_) => true,
            },
            Found::Index(index) => index != 0,
            Found::Missing => false,
        }
    }

    /// The array at `path`, if it is one.
    pub fn array(&self, path: &str) -> &'a [Value] {
        match self.resolve(path) {
            Found::Value(Value::Array(items)) => items,
            _ => &[],
        }
    }

    /// Replaces every `{{ path }}` in `template` (the path holds no braces,
    /// like the designer's `/\{\{\s*([^{}]*?)\s*\}\}/g`). Anything that is
    /// not a complete placeholder stays as written.
    pub fn bind(&self, template: &str) -> String {
        let mut out = String::with_capacity(template.len());
        let mut rest = template;
        while let Some((start, path, end)) = next_placeholder(rest) {
            out.push_str(&rest[..start]);
            out.push_str(&self.text(path));
            rest = &rest[end..];
        }
        out.push_str(rest);
        out
    }
}

/// The first placeholder in `text`: its start, the path inside the braces
/// and the end (exclusive).
fn next_placeholder(text: &str) -> Option<(usize, &str, usize)> {
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(offset) = text[from..].find("{{") {
        let start = from + offset;
        let inner = start + 2;
        let close = bytes[inner..]
            .iter()
            .position(|&b| b == b'{' || b == b'}')
            .map(|i| inner + i);
        match close {
            Some(close) if bytes[close] == b'}' && bytes.get(close + 1) == Some(&b'}') => {
                return Some((start, &text[inner..close], close + 2));
            }
            Some(_) => from = start + 1,
            None => return None,
        }
    }
    None
}

/// Whether `text` contains a complete placeholder.
pub(super) fn has_placeholder(text: &str) -> bool {
    next_placeholder(text).is_some()
}

/// The value at a dot path (`a.b.0.c`; array indices are numbers). An empty
/// path is missing.
fn lookup<'a>(mut value: &'a Value, path: &str) -> Option<&'a Value> {
    if path.is_empty() {
        return None;
    }
    for key in path.split('.') {
        value = match value {
            Value::Object(map) => map.get(key)?,
            Value::Array(items) => {
                // Canonical indices only, like JavaScript property access.
                let canonical = key == "0"
                    || (!key.starts_with('0')
                        && !key.is_empty()
                        && key.bytes().all(|b| b.is_ascii_digit()));
                if !canonical {
                    return None;
                }
                items.get(key.parse::<usize>().ok()?)?
            }
            _ => return None,
        };
    }
    Some(value)
}

/// Strings as they are, numbers like JavaScript's `String(n)`, booleans as
/// `true`/`false`, anything else as "".
fn to_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                n.as_f64().map(js_number).unwrap_or_default()
            }
        }
        Value::Null | Value::Array(_) | Value::Object(_) => String::new(),
    }
}

/// Formats `n` like JavaScript's `Number.prototype.toString()`: the
/// shortest digits that round-trip, plain notation for exponents -7 < e <
/// 21, otherwise `1.5e+21` / `1e-7`.
pub(super) fn js_number(n: f64) -> String {
    if n == 0.0 {
        return "0".to_owned();
    }
    if !n.is_finite() {
        return if n.is_nan() {
            "NaN".to_owned()
        } else if n > 0.0 {
            "Infinity".to_owned()
        } else {
            "-Infinity".to_owned()
        };
    }
    // `{:e}` gives the shortest round-trip digits: "-1.2345e-7".
    let scientific = format!("{:e}", n.abs());
    let (mantissa, exponent) = scientific
        .split_once('e')
        .unwrap_or((scientific.as_str(), "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let k = digits.len() as i32;
    // The decimal point sits after `point` digits.
    let point = exponent + 1;
    let mut out = String::new();
    if n < 0.0 {
        out.push('-');
    }
    if k <= point && point <= 21 {
        out.push_str(&digits);
        out.extend(std::iter::repeat_n('0', (point - k) as usize));
    } else if 0 < point && point <= 21 {
        out.push_str(&digits[..point as usize]);
        out.push('.');
        out.push_str(&digits[point as usize..]);
    } else if -6 < point && point <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-point) as usize));
        out.push_str(&digits);
    } else {
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if point > 0 { '+' } else { '-' });
        out.push_str(&(point - 1).abs().to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn placeholders_resolve_dot_paths_and_trim_whitespace() {
        let data = json!({
            "name": "张三",
            "order": { "items": [{ "sku": "A-1" }, { "sku": "B-2" }], "paid": true },
            "count": 3,
        });
        let scope = Scope::record(&data);
        assert_eq!(
            scope.bind("{{ name }}/{{order.items.1.sku}}/{{order.paid}}/{{count}}"),
            "张三/B-2/true/3"
        );
        // Missing values, nulls, objects and arrays print nothing.
        assert_eq!(
            scope.bind("[{{missing}}][{{order}}][{{order.items}}][{{name.x}}][{{}}]"),
            "[][][][][]"
        );
        // Array indices must be plain numbers.
        assert_eq!(
            scope.bind("{{order.items.-1.sku}}{{order.items.01.sku}}{{order.items.0.sku}}"),
            "A-1"
        );
    }

    #[test]
    fn unclosed_placeholders_stay_literal() {
        let data = json!({ "a": "x" });
        let scope = Scope::record(&data);
        assert_eq!(scope.bind("{{a}} {{a"), "x {{a");
        assert_eq!(scope.bind("{a}} }} {{"), "{a}} }} {{");
        // Paths hold no braces: the innermost pair is the placeholder.
        assert_eq!(scope.bind("{{{a}}}"), "{x}");
        assert_eq!(scope.bind("{{a}b}} {{ a }}"), "{{a}b}} x");
        assert!(has_placeholder("x {{ a }}"));
        assert!(!has_placeholder("x {{ a"));
        assert!(!has_placeholder("}} {{"));
    }

    #[test]
    fn rows_see_their_index_and_the_root() {
        let root = json!({ "shop": "混沌", "lines": [{ "sku": "A" }, "plain"] });
        let rows = Scope::record(&root).array("lines");
        assert_eq!(rows.len(), 2);
        let first = Scope::row(&rows[0], &root, 1);
        assert_eq!(
            first.bind("{{$index}}. {{sku}} @ {{$root.shop}} {{shop}}"),
            "1. A @ 混沌 "
        );
        let second = Scope::row(&rows[1], &root, 2);
        assert_eq!(second.bind("{{$index}}:{{sku}}"), "2:");
        // `$index` means nothing outside a table.
        assert_eq!(Scope::record(&root).bind("{{$index}}"), "");
        assert!(Scope::record(&root).array("shop").is_empty());
    }

    #[test]
    fn truthiness_follows_the_contract() {
        let data = json!({
            "s": "x", "empty": "", "zero": 0, "n": -2.5, "t": true, "f": false,
            "a": [1], "none": [], "o": {}, "null": null,
        });
        let scope = Scope::record(&data);
        for path in ["s", "n", "t", "a", "o", " s "] {
            assert!(scope.truthy(path), "{path}");
        }
        for path in ["empty", "zero", "f", "none", "null", "missing", ""] {
            assert!(!scope.truthy(path), "{path}");
        }
    }

    #[test]
    fn numbers_print_like_javascript() {
        let cases: [(Value, &str); 14] = [
            (json!(0), "0"),
            (json!(-0.0), "0"),
            (json!(42), "42"),
            (json!(-7), "-7"),
            (json!(1.0), "1"),
            (json!(1.5), "1.5"),
            (json!(0.1), "0.1"),
            (json!(19.99), "19.99"),
            (json!(0.000001), "0.000001"),
            (json!(0.0000001), "1e-7"),
            (json!(1e21), "1e+21"),
            (json!(1.5e300), "1.5e+300"),
            (json!(123456789012345680000.0), "123456789012345680000"),
            (json!(-1.25e-10), "-1.25e-10"),
        ];
        for (value, expected) in cases {
            assert_eq!(to_text(&value), expected, "{value}");
        }
        assert_eq!(
            to_text(&json!(18446744073709551615u64)),
            "18446744073709551615"
        );
    }
}
