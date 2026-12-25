//! 许可证表达式与允许范围（docs/governance/dependency-security.md §4.1、§9.1）。

use std::collections::BTreeSet;

/// 按允许的许可证判断一个 SPDX 表达式：`OR` 有一个分支获准即可，`AND` 要求全部获准。
/// `WITH` 例外不在允许范围内；写法无法解析时返回错误，不当作获准。
pub(super) fn permitted(expression: &str, allowed: &BTreeSet<String>) -> Result<bool, String> {
    let spaced = expression.replace('(', " ( ").replace(')', " ) ");
    let tokens: Vec<_> = spaced.split_whitespace().collect();
    let mut parser = Parser {
        tokens: &tokens,
        allowed,
    };
    match parser.any() {
        Some(result) if parser.tokens.is_empty() => Ok(result),
        _ => Err(format!("无法解析许可证 `{expression}`")),
    }
}

struct Parser<'a> {
    tokens: &'a [&'a str],
    allowed: &'a BTreeSet<String>,
}

impl<'a> Parser<'a> {
    fn any(&mut self) -> Option<bool> {
        let mut result = self.all()?;
        while self.take("OR") {
            result |= self.all()?;
        }
        Some(result)
    }

    fn all(&mut self) -> Option<bool> {
        let mut result = self.one()?;
        while self.take("AND") {
            result &= self.one()?;
        }
        Some(result)
    }

    fn one(&mut self) -> Option<bool> {
        if self.take("(") {
            let result = self.any()?;
            return self.take(")").then_some(result);
        }
        let name = self.name()?;
        if self.take("WITH") {
            self.name()?;
            return Some(false);
        }
        Some(self.allowed.contains(name))
    }

    fn name(&mut self) -> Option<&'a str> {
        let (name, rest) = self.tokens.split_first()?;
        if ["OR", "AND", "WITH", "(", ")"].contains(name) {
            return None;
        }
        self.tokens = rest;
        Some(name)
    }

    fn take(&mut self, expected: &str) -> bool {
        match self.tokens.split_first() {
            Some((token, rest)) if *token == expected => {
                self.tokens = rest;
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expressions_follow_the_allowed_list() {
        let allowed = ["MIT", "Apache-2.0", "Unicode-3.0"]
            .map(str::to_owned)
            .into();
        for (expression, expected) in [
            ("MIT", true),
            ("ISC", false),
            ("ISC OR MIT", true),
            ("MIT AND ISC", false),
            ("(MIT OR Apache-2.0) AND Unicode-3.0", true),
            ("(ISC OR GPL-3.0-only) AND MIT", false),
            // AND 先于 OR 结合。
            ("MIT OR ISC AND ISC", true),
            ("Apache-2.0 WITH LLVM-exception", false),
            (
                "CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception",
                true,
            ),
        ] {
            assert_eq!(
                permitted(expression, &allowed),
                Ok(expected),
                "{expression}"
            );
        }
        for malformed in [
            "",
            "MIT OR",
            "(MIT",
            "MIT)",
            "MIT Apache-2.0",
            "SEE LICENSE IN LICENSE",
        ] {
            assert!(permitted(malformed, &allowed).is_err(), "{malformed}");
        }
    }
}
