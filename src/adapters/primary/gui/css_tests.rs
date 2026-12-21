//! Guards over `assets/css/*.css`: reduced-motion coverage, token usage and the
//! docs/css-techniques.md deny-list.

use super::assets::{
    ACTIVITY_CSS, COMPONENTS_CSS, CONTROL_CENTER_CSS, GALLERY_HTML, PROMPT_CSS, SETTINGS_CSS,
    THEME_CSS,
};
use super::rules_html::RULES_CSS;
use super::tokens::{declarations, strip_comments};

/// One CSS rule: its prelude (`.a, .b` or `@media ...`) and the raw text between its braces.
#[derive(Debug)]
struct Rule<'a> {
    prelude: &'a str,
    body: &'a str,
}

impl<'a> Rule<'a> {
    fn selectors(&self) -> Vec<&'a str> {
        self.prelude.split(',').map(str::trim).collect()
    }
}

/// Splits comment-free CSS into its top-level rules (brace matching, no strings).
fn parse_rules(css: &str) -> Vec<Rule<'_>> {
    let mut rules = Vec::new();
    let mut depth = 0_usize;
    let mut prelude_start = 0;
    let mut body_start = 0;
    let mut prelude = "";
    for (i, ch) in css.char_indices() {
        match ch {
            '{' => {
                if depth == 0 {
                    prelude = css.get(prelude_start..i).unwrap_or_default().trim();
                    body_start = i + 1;
                }
                depth += 1;
            }
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    rules.push(Rule {
                        prelude,
                        body: css.get(body_start..i).unwrap_or_default(),
                    });
                    prelude_start = i + 1;
                }
            }
            _ => {}
        }
    }
    rules
}

fn is_reduce_media(rule: &Rule<'_>) -> bool {
    rule.prelude.starts_with("@media") && rule.prelude.contains("prefers-reduced-motion: reduce")
}

/// Value of the declaration `property` in a rule body, if present.
fn property<'a>(body: &'a str, property: &str) -> Option<&'a str> {
    body.split(';').find_map(|decl| {
        let (name, value) = decl.split_once(':')?;
        (name.trim() == property).then_some(value.trim())
    })
}

fn mentions_word(haystack: &str, word: &str) -> bool {
    haystack
        .split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
        .any(|token| token == word)
}

/// Every selector that runs `@keyframes NAME`, found outside the reduce blocks.
fn animated_selectors<'a>(rules: &[Rule<'a>], name: &str) -> Vec<&'a str> {
    let mut found = Vec::new();
    for rule in rules {
        if rule.prelude.starts_with('@') {
            continue;
        }
        let animates = ["animation", "animation-name"]
            .iter()
            .filter_map(|p| property(rule.body, p))
            .any(|value| mentions_word(value, name));
        if animates {
            found.extend(rule.selectors());
        }
    }
    found
}

fn keyframe_names<'a>(rules: &[Rule<'a>]) -> Vec<&'a str> {
    rules
        .iter()
        .filter_map(|r| r.prelude.strip_prefix("@keyframes").map(str::trim))
        .collect()
}

const RM_PREFIX: &str = "body.reduce-motion ";

#[test]
fn every_keyframes_is_disabled_by_both_reduced_motion_paths() {
    for (file, css) in [
        ("components.css", COMPONENTS_CSS),
        ("theme.css", THEME_CSS),
        ("prompt.css", PROMPT_CSS),
        ("rules.css", RULES_CSS),
        ("activity.css", ACTIVITY_CSS),
        ("control-center.css", CONTROL_CENTER_CSS),
        ("settings.css", SETTINGS_CSS),
    ] {
        let css = strip_comments(css);
        let rules = parse_rules(&css);
        let names = keyframe_names(&rules);
        if file == "components.css" {
            assert!(!names.is_empty(), "components.css should define animations");
        }
        let media_rules: Vec<Rule<'_>> = rules
            .iter()
            .filter(|r| is_reduce_media(r))
            .flat_map(|r| parse_rules(r.body))
            .collect();
        let class_rules: Vec<&Rule<'_>> = rules
            .iter()
            .filter(|r| r.prelude.starts_with(RM_PREFIX))
            .collect();
        assert!(
            !names.is_empty() || (media_rules.is_empty() && class_rules.is_empty()),
            "{file}: reduce rules without animations"
        );
        for name in names {
            let users = animated_selectors(&rules, name);
            assert!(!users.is_empty(), "{file}: @keyframes {name} is never used");
            for selector in users {
                let in_media = media_rules.iter().any(|r| {
                    r.selectors().contains(&selector)
                        && property(r.body, "animation") == Some("none")
                });
                let in_class = class_rules.iter().any(|r| {
                    r.selectors()
                        .iter()
                        .filter_map(|s| s.strip_prefix(RM_PREFIX))
                        .any(|s| s == selector)
                        && property(r.body, "animation") == Some("none")
                });
                assert!(
                    in_media,
                    "{file}: `{selector}` (@keyframes {name}) not stopped in the @media reduce block"
                );
                assert!(
                    in_class,
                    "{file}: `{selector}` (@keyframes {name}) not stopped under body.reduce-motion"
                );
            }
        }
    }
}

#[test]
fn every_transition_is_shortened_by_both_reduced_motion_paths() {
    let css = strip_comments(COMPONENTS_CSS);
    let rules = parse_rules(&css);
    let media_hit = rules
        .iter()
        .filter(|r| is_reduce_media(r))
        .flat_map(|r| parse_rules(r.body))
        .any(|r| r.selectors().contains(&"*") && r.body.contains("transition-duration: .01ms"));
    let class_hit = rules.iter().any(|r| {
        r.selectors().contains(&"body.reduce-motion *")
            && r.body.contains("transition-duration: .01ms")
    });
    assert!(
        media_hit,
        "reduce @media block lacks the universal transition rule"
    );
    assert!(
        class_hit,
        "body.reduce-motion lacks the universal transition rule"
    );
}

#[test]
fn the_reduced_motion_helper_rejects_a_missing_mirror() {
    let css = "@keyframes spin { to { rotate: 1turn; } } .x { animation: spin 1s; } \
               @media (prefers-reduced-motion: reduce) { .x { animation: none; } }";
    let rules = parse_rules(css);
    assert_eq!(keyframe_names(&rules), ["spin"]);
    assert_eq!(animated_selectors(&rules, "spin"), [".x"]);
    assert!(!rules.iter().any(|r| r.prelude.starts_with(RM_PREFIX)));
}

fn var_uses(css: &str) -> Vec<&str> {
    css.split("var(--")
        .skip(1)
        .filter_map(|rest| {
            let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))?;
            rest.get(..end)
        })
        .collect()
}

#[test]
fn every_custom_property_used_by_components_is_declared() {
    let theme = strip_comments(THEME_CSS);
    let components = strip_comments(COMPONENTS_CSS);
    let mut declared: Vec<String> = Vec::new();
    for css in [&theme, &components] {
        for rule in parse_rules(css).iter().flat_map(|r| {
            let mut nested = parse_rules(r.body);
            nested.push(Rule {
                prelude: r.prelude,
                body: r.body,
            });
            nested
        }) {
            declared.extend(
                declarations(rule.body)
                    .iter()
                    .map(|(n, _)| n.trim_start_matches("--").to_owned()),
            );
        }
    }
    // Per-instance values set inline in markup.
    declared.push("i".to_owned());
    let prompt = strip_comments(PROMPT_CSS);
    let rules = strip_comments(RULES_CSS);
    let activity = strip_comments(ACTIVITY_CSS);
    let control_center = strip_comments(CONTROL_CENTER_CSS);
    let settings = strip_comments(SETTINGS_CSS);
    for (file, css) in [
        ("components.css", &components),
        ("gallery.html", &GALLERY_HTML.to_owned()),
        ("prompt.css", &prompt),
        ("rules.css", &rules),
        ("activity.css", &activity),
        ("control-center.css", &control_center),
        ("settings.css", &settings),
    ] {
        for used in var_uses(css) {
            assert!(
                declared.iter().any(|d| d == used),
                "{file} uses undeclared var(--{used})"
            );
        }
    }
}

#[test]
fn the_deny_list_from_css_techniques_stays_out() {
    let banned = [
        "@property",
        "scrollbar-gutter",
        ":placeholder-shown",
        "background-blend-mode",
        "mix-blend-mode",
        "backdrop-filter",
        "animation-timeline",
        "scroll-timeline",
        "view-timeline",
        "scrollbar-width",
        "counter-reset",
        "counter-increment",
        "counter(",
        "clip-path",
        "perspective",
        "preserve-3d",
        "drop-shadow(",
        "blur(",
        "conic-gradient",
        "corner-shape",
        "mask-size",
        "scroll-snap",
    ];
    for (file, css) in [
        ("theme.css", THEME_CSS),
        ("components.css", COMPONENTS_CSS),
        ("gallery.html", GALLERY_HTML),
        ("prompt.css", PROMPT_CSS),
        ("rules.css", RULES_CSS),
        ("activity.css", ACTIVITY_CSS),
        ("control-center.css", CONTROL_CENTER_CSS),
        ("settings.css", SETTINGS_CSS),
    ] {
        let css = strip_comments(css);
        for word in banned {
            assert!(
                !css.contains(word),
                "{file} uses `{word}` (docs/css-techniques.md NOT USED / unsupported)"
            );
        }
    }
}

#[test]
fn only_the_primary_button_and_floating_surfaces_carry_the_layered_shadow() {
    let css = strip_comments(COMPONENTS_CSS);
    let allowed = [".btn.primary", ".menu", ".fab-menu .item", ".fab-btn"];
    for rule in parse_rules(&css) {
        if rule.body.contains("0 8px 24px -6px") {
            assert!(
                rule.selectors().iter().all(|s| allowed.contains(s)),
                "layered shadow on {:?}",
                rule.prelude
            );
        }
    }
}

#[test]
fn rule_parser_handles_nesting() {
    let rules = parse_rules("a { x: 1; } @media (m) { b { y: 2; } c { z: 3; } }");
    assert_eq!(rules.len(), 2);
    assert_eq!(parse_rules(rules.get(1).map_or("", |r| r.body)).len(), 2);
}
