//! The eight serde case conventions of `rename_all`, applied to a field name as serde applies
//! them, so a reported path is the key serde reads.

/// A serde case convention.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Case {
    Lower,
    Upper,
    Pascal,
    Camel,
    Snake,
    ScreamingSnake,
    Kebab,
    ScreamingKebab,
}

/// The names `rename_all` accepts, in serde's order.
pub(crate) const NAMES: [(&str, Case); 8] = [
    ("lowercase", Case::Lower),
    ("UPPERCASE", Case::Upper),
    ("PascalCase", Case::Pascal),
    ("camelCase", Case::Camel),
    ("snake_case", Case::Snake),
    ("SCREAMING_SNAKE_CASE", Case::ScreamingSnake),
    ("kebab-case", Case::Kebab),
    ("SCREAMING-KEBAB-CASE", Case::ScreamingKebab),
];

impl Case {
    /// The convention named `name`, as serde spells it.
    pub(crate) fn from_name(name: &str) -> Option<Case> {
        NAMES
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, case)| *case)
    }

    /// Applies the convention to a field name that is written in snake case, as serde does:
    /// `lowercase` and `snake_case` keep it, the upper forms uppercase it, `PascalCase` drops
    /// each `_` and uppercases the letter after it and the first letter, `camelCase` is
    /// `PascalCase` with a lowercase first letter, and the kebab forms write `-` for `_`.
    pub(crate) fn apply(self, field: &str) -> String {
        match self {
            Case::Lower | Case::Snake => field.to_owned(),
            Case::Upper | Case::ScreamingSnake => field.to_ascii_uppercase(),
            Case::Pascal => pascal(field),
            Case::Camel => {
                let pascal = pascal(field);
                let mut chars = pascal.chars();
                match chars.next() {
                    Some(first) => first.to_ascii_lowercase().to_string() + chars.as_str(),
                    None => pascal,
                }
            }
            Case::Kebab => field.replace('_', "-"),
            Case::ScreamingKebab => field.to_ascii_uppercase().replace('_', "-"),
        }
    }
}

impl Case {
    /// Applies the convention to a variant name that is written in Pascal case, as serde does.
    pub(crate) fn apply_to_variant(self, variant: &str) -> String {
        let snake = || {
            let mut out = String::with_capacity(variant.len());
            for (index, ch) in variant.char_indices() {
                if index > 0 && ch.is_uppercase() {
                    out.push('_');
                }
                out.push(ch.to_ascii_lowercase());
            }
            out
        };
        match self {
            Case::Lower => variant.to_ascii_lowercase(),
            Case::Upper => variant.to_ascii_uppercase(),
            Case::Pascal => variant.to_owned(),
            Case::Camel => {
                let mut chars = variant.chars();
                match chars.next() {
                    Some(first) => first.to_ascii_lowercase().to_string() + chars.as_str(),
                    None => String::new(),
                }
            }
            Case::Snake => snake(),
            Case::ScreamingSnake => snake().to_ascii_uppercase(),
            Case::Kebab => snake().replace('_', "-"),
            Case::ScreamingKebab => snake().to_ascii_uppercase().replace('_', "-"),
        }
    }
}

/// The `PascalCase` form of a snake case name.
fn pascal(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut capitalize = true;
    for ch in field.chars() {
        if ch == '_' {
            capitalize = true;
        } else if capitalize {
            out.push(ch.to_ascii_uppercase());
            capitalize = false;
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_convention_matches_serde() {
        let table: [(&str, [&str; 4]); 8] = [
            ("lowercase", ["user_id", "x", "a2_b", "type"]),
            ("UPPERCASE", ["USER_ID", "X", "A2_B", "TYPE"]),
            ("PascalCase", ["UserId", "X", "A2B", "Type"]),
            ("camelCase", ["userId", "x", "a2B", "type"]),
            ("snake_case", ["user_id", "x", "a2_b", "type"]),
            ("SCREAMING_SNAKE_CASE", ["USER_ID", "X", "A2_B", "TYPE"]),
            ("kebab-case", ["user-id", "x", "a2-b", "type"]),
            ("SCREAMING-KEBAB-CASE", ["USER-ID", "X", "A2-B", "TYPE"]),
        ];
        for (name, expected) in table {
            let case = Case::from_name(name).expect("a known convention");
            let got: Vec<String> = ["user_id", "x", "a2_b", "type"]
                .iter()
                .map(|field| case.apply(field))
                .collect();
            assert_eq!(got, expected, "{name}");
        }
    }

    #[test]
    fn odd_names_do_not_panic() {
        assert_eq!(Case::Camel.apply("_"), "");
        assert_eq!(Case::Camel.apply(""), "");
        assert_eq!(Case::Pascal.apply("__a__b"), "AB");
        assert_eq!(Case::Camel.apply("é_é"), "éé");
        assert!(Case::from_name("camel_case").is_none());
    }
}
