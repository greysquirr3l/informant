//! A small reader for the `--token: value;` declarations in `theme.css`.
//!
//! It understands exactly what the theme uses: `#rrggbb[aa]` literals,
//! `var(--name)` references inside the same block, and
//! `color-mix(in srgb, A p%, B)`.

use gpui::Rgba;

use super::theme::ThemeError;

const MAX_DEPTH: usize = 8;

/// Removes `/* ... */` comments.
pub(super) fn strip_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(rest.get(..start).unwrap_or_default());
        let after = rest.get(start + 2..).unwrap_or_default();
        match after.find("*/") {
            Some(end) => rest = after.get(end + 2..).unwrap_or_default(),
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// The text between the braces of the first `selector {` rule found after
/// `after` (or from the start). `css` must be comment-free.
pub(super) fn rule_block<'a>(css: &'a str, selector: &str, after: Option<&str>) -> Option<&'a str> {
    let from = match after {
        Some(marker) => css.find(marker)? + marker.len(),
        None => 0,
    };
    let haystack = css.get(from..)?;
    let needle = format!("{selector} {{");
    let open = haystack.find(&needle)? + needle.len();
    let body = haystack.get(open..)?;
    let close = body.find('}')?;
    body.get(..close)
}

/// `(name, value)` pairs of every `--name: value;` declaration in `block`.
pub(super) fn declarations(block: &str) -> Vec<(&str, &str)> {
    block
        .split(';')
        .filter_map(|decl| {
            let (name, value) = decl.split_once(':')?;
            let name = name.trim();
            name.starts_with("--").then_some((name, value.trim()))
        })
        .collect()
}

/// Resolves the token `name` against `decls`.
pub(super) fn resolve(name: &str, decls: &[(&str, &str)]) -> Result<Rgba, ThemeError> {
    resolve_depth(name, decls, 0)
}

fn lookup<'a>(name: &str, decls: &[(&'a str, &'a str)]) -> Option<&'a str> {
    decls.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

fn resolve_depth(name: &str, decls: &[(&str, &str)], depth: usize) -> Result<Rgba, ThemeError> {
    let value = lookup(name, decls).ok_or_else(|| ThemeError::MissingToken(name.to_owned()))?;
    value_to_rgba(name, value, decls, depth)
}

fn bad(token: &str, value: &str) -> ThemeError {
    ThemeError::BadValue {
        token: token.to_owned(),
        value: value.to_owned(),
    }
}

fn value_to_rgba(
    token: &str,
    value: &str,
    decls: &[(&str, &str)],
    depth: usize,
) -> Result<Rgba, ThemeError> {
    if depth > MAX_DEPTH {
        return Err(bad(token, value));
    }
    let value = value.trim();
    if let Some(hex) = value.strip_prefix('#') {
        return parse_hex(hex).ok_or_else(|| bad(token, value));
    }
    if let Some(inner) = value
        .strip_prefix("var(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return resolve_depth(inner.trim(), decls, depth + 1);
    }
    if let Some(inner) = value
        .strip_prefix("color-mix(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return mix(token, inner, decls, depth);
    }
    Err(bad(token, value))
}

fn parse_hex(hex: &str) -> Option<Rgba> {
    let channel = |i: usize| -> Option<f32> {
        let pair = hex.get(i * 2..i * 2 + 2)?;
        u8::from_str_radix(pair, 16)
            .ok()
            .map(|v| f32::from(v) / 255.0)
    };
    match hex.len() {
        6 => Some(Rgba {
            r: channel(0)?,
            g: channel(1)?,
            b: channel(2)?,
            a: 1.0,
        }),
        8 => Some(Rgba {
            r: channel(0)?,
            g: channel(1)?,
            b: channel(2)?,
            a: channel(3)?,
        }),
        _ => None,
    }
}

/// One `color-mix` operand: a colour and the optional percentage after it.
fn operand(
    token: &str,
    text: &str,
    decls: &[(&str, &str)],
    depth: usize,
) -> Result<(Rgba, Option<f32>), ThemeError> {
    let text = text.trim();
    let (color_text, pct) = match text.rsplit_once(' ') {
        Some((head, tail)) if tail.ends_with('%') => {
            let pct: f32 = tail
                .trim_end_matches('%')
                .parse()
                .map_err(|_| bad(token, text))?;
            (head.trim(), Some(pct / 100.0))
        }
        _ => (text, None),
    };
    Ok((value_to_rgba(token, color_text, decls, depth + 1)?, pct))
}

fn mix(token: &str, args: &str, decls: &[(&str, &str)], depth: usize) -> Result<Rgba, ThemeError> {
    let mut parts = args.split(',');
    if parts.next().map(str::trim) != Some("in srgb") {
        return Err(bad(token, args));
    }
    let first = parts.next().ok_or_else(|| bad(token, args))?;
    let second = parts.next().ok_or_else(|| bad(token, args))?;
    if parts.next().is_some() {
        return Err(bad(token, args));
    }
    let (a, pa) = operand(token, first, decls, depth)?;
    let (b, pb) = operand(token, second, decls, depth)?;
    let weight_a = match (pa, pb) {
        (Some(p), _) => p,
        (None, Some(p)) => 1.0 - p,
        (None, None) => 0.5,
    };
    let lerp = |x: f32, y: f32| x.mul_add(weight_a, y * (1.0 - weight_a));
    Ok(Rgba {
        r: lerp(a.r, b.r),
        g: lerp(a.g, b.g),
        b: lerp(a.b, b.b),
        a: lerp(a.a, b.a),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn comments_are_removed() {
        assert_eq!(strip_comments("a/* x */b/* y */c"), "abc");
        assert_eq!(strip_comments("a/* open"), "a");
    }

    #[test]
    fn hex_var_and_mix_resolve() -> R {
        let decls = declarations(
            "--a: #ff0000; --b: #0000ff; --m: color-mix(in srgb, var(--a) 25%, var(--b)); --v: var(--a);",
        );
        let m = resolve("--m", &decls)?;
        assert!((m.r - 0.25).abs() < 1e-5 && (m.b - 0.75).abs() < 1e-5);
        assert_eq!(resolve("--v", &decls)?, resolve("--a", &decls)?);
        let alpha = parse_hex("00000080").ok_or("alpha hex")?;
        assert!((alpha.a - 128.0 / 255.0).abs() < 1e-5);
        Ok(())
    }

    #[test]
    fn bad_input_is_an_error_not_a_panic() {
        let decls = declarations("--a: nonsense; --loop: var(--loop);");
        assert!(matches!(
            resolve("--a", &decls),
            Err(ThemeError::BadValue { .. })
        ));
        assert!(matches!(
            resolve("--loop", &decls),
            Err(ThemeError::BadValue { .. })
        ));
        assert!(matches!(
            resolve("--none", &decls),
            Err(ThemeError::MissingToken(_))
        ));
        assert!(parse_hex("12345").is_none());
    }

    #[test]
    fn block_lookup_respects_the_marker() {
        let css = "body { --x: #000000; } @media (m) { body { --x: #ffffff; } }";
        assert_eq!(
            rule_block(css, "body", None).map(str::trim),
            Some("--x: #000000;")
        );
        assert_eq!(
            rule_block(css, "body", Some("@media (m) {")).map(str::trim),
            Some("--x: #ffffff;")
        );
        assert!(rule_block(css, "html", None).is_none());
    }
}
