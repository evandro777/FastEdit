//! What is checked as data while typing: JSON, XML, TOML and YAML. Only the first error is found.

use code_edit::format::{self, Lang, Problem, ProblemKind};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Syntax {
    Json,
    Xml,
    Toml,
    Yaml,
}

impl Syntax {
    /// TOML and YAML go by the name alone: there is no TOML grammar, and none of them is formatted.
    pub fn of_name(name: &str) -> Option<Self> {
        match name.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
            "toml" => Some(Self::Toml),
            "yaml" | "yml" => Some(Self::Yaml),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::Xml => "XML",
            Self::Toml => "TOML",
            Self::Yaml => "YAML",
        }
    }
}

pub fn check(text: &str, syntax: Syntax) -> Result<(), Problem> {
    let parse = |offset, detail: &str| Problem::at(text, ProblemKind::Parse, offset, detail.to_string());
    match syntax {
        Syntax::Json => {
            format::check(text, Lang::Json)?;
            format::json_duplicate_key(text).map_or(Ok(()), Err)
        }
        Syntax::Xml => format::check(text, Lang::Xml),
        Syntax::Toml => text
            .parse::<toml::Table>()
            .map(drop)
            .map_err(|e| parse(e.span().map_or(0, |s| s.start), e.message())),
        Syntax::Yaml => match saphyr_parser::Parser::new_from_str(text).find_map(Result::err) {
            Some(e) => {
                let at = e.marker();
                Err(parse(format::offset_of(text, at.line(), at.col()), e.info()))
            }
            None => Ok(()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broken_data_is_found_where_it_breaks() {
        for (syntax, good, bad, line) in [
            (Syntax::Json, "{\"a\":1}", "{\"a\":1,\n\"a\":2}", 2),
            (Syntax::Toml, "[a]\nb = 1\n", "[a]\nb = 1\nb = 2\n", 3),
            (Syntax::Toml, "k = \"é\"\n", "k = \"é\" x\n", 1),
            (Syntax::Yaml, "a:\n  - 1\n---\nb: é\n", "a: 1\nb: [é, 2\n", 3),
            (Syntax::Yaml, "a:\n  b: 1\n", "a:\n\tb: 1\n", 2),
        ] {
            assert!(check(good, syntax).is_ok(), "{good}");
            assert_eq!(check(bad, syntax).unwrap_err().line, line, "{bad}");
        }
        let p = check("é: 'x' y", Syntax::Yaml).unwrap_err();
        assert_eq!((p.line, p.column), (1, 8));
    }

    /// The release build aborts on a stack overflow, so a hostile file must be an error, not a crash.
    #[test]
    fn deep_nesting_does_not_overflow() {
        for syntax in [Syntax::Json, Syntax::Toml, Syntax::Yaml] {
            let _ = check(&"[".repeat(500_000), syntax);
            let _ = check(&format!("a = {}", "{a=".repeat(100_000)), syntax);
        }
    }

    #[test]
    fn the_name_says_toml_or_yaml() {
        assert_eq!(Syntax::of_name("Cargo.TOML"), Some(Syntax::Toml));
        assert_eq!(Syntax::of_name("a.yml"), Some(Syntax::Yaml));
        assert_eq!(Syntax::of_name("toml"), None);
    }
}
