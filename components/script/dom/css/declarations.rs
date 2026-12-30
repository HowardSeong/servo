// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::borrow::Cow;

use cssparser::{Parser, Token};
use style::context::QuirksMode;
use style::error_reporting::ParseErrorReporter;
use style::properties::PropertyDeclarationBlock;
use style::stylesheets::{CssRuleType, UrlExtraData};

/// A stray closing brace at the beginning of a declaration invalidates
/// that declaration. RuleBodyParser skips these tokens when parsing a block.
/// Use a same-width invalid declaration prefix to retain source positions
/// and let the parser perform normal error recovery up to the next semicolon.
/// Parser::next skips nested blocks, strings, comments and escaped delimiters.
fn declaration_input(source: &str) -> Cow<'_, str> {
    if !source.contains('}') {
        return Cow::Borrowed(source);
    }
    let mut parser = Parser::new(source);
    let mut output = Cow::Borrowed(source);
    let mut at_start = true;
    let mut at_rule = false;
    while let Ok(token) = parser.next() {
        match token {
            Token::Semicolon => {
                at_start = true;
                at_rule = false;
            },
            Token::AtKeyword(_) if at_start => {
                at_start = false;
                at_rule = true;
            },
            Token::CurlyBracketBlock if at_rule => {
                at_start = true;
                at_rule = false;
            },
            Token::CloseCurlyBracket if at_start => {
                let end = parser.position().byte_index();
                output.to_mut().replace_range(end - 1..end, "!");
                at_start = false;
            },
            _ => at_start = false,
        }
    }
    output
}

pub(crate) fn parse_style_attribute(
    source: &str,
    base: &UrlExtraData,
    reporter: Option<&dyn ParseErrorReporter>,
    quirks: QuirksMode,
    rule: CssRuleType,
) -> PropertyDeclarationBlock {
    style::properties::parse_style_attribute(
        &declaration_input(source),
        base,
        reporter,
        quirks,
        rule,
    )
}
