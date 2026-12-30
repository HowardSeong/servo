// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::cell::Cell;

use crate::dom::css::declarations::parse_style_attribute;
use servo_url::ServoUrl;
use style::context::QuirksMode;
use style::error_reporting::{ContextualParseError, ParseErrorReporter};
use style::properties::PropertyDeclarationBlock;
use style::stylesheets::{CssRuleType, UrlExtraData};

/// A single document-local entry. Keep the parsed block only after a repeat,
/// so unique inline styles don't require copying their declarations.
#[derive(Default, MallocSizeOf)]
pub(super) struct InlineStyleCache {
    source: String,
    parsed: Option<Box<ParsedStyle>>,
}

#[derive(MallocSizeOf)]
struct ParsedStyle {
    base: ServoUrl,
    #[ignore_malloc_size_of = "Fieldless enum"]
    quirks: QuirksMode,
    declarations: PropertyDeclarationBlock,
}

struct Reporter<'a> {
    target: &'a dyn ParseErrorReporter,
    failed: Cell<bool>,
}

impl ParseErrorReporter for Reporter<'_> {
    fn report_error(
        &self,
        url: &UrlExtraData,
        location: cssparser::SourceLocation,
        error: ContextualParseError,
    ) {
        self.failed.set(true);
        self.target.report_error(url, location, error);
    }
}

impl InlineStyleCache {
    pub(super) fn parse(
        &mut self,
        source: &str,
        base: ServoUrl,
        quirks: QuirksMode,
        target: &dyn ParseErrorReporter,
    ) -> PropertyDeclarationBlock {
        let eligible = !source.is_empty() && source.len() <= 1024;
        let repeated = eligible && self.source == source;
        if repeated
            && let Some(previous) = &self.parsed
            && previous.quirks == quirks
            && previous.base == base
        {
            // CSSOM can mutate the element's block in place. Never hand out
            // the cached block or share a writable block between elements.
            return previous.declarations.clone();
        }

        let reporter = Reporter {
            target,
            failed: Cell::new(false),
        };
        let declarations = parse_style_attribute(
            source,
            &UrlExtraData(base.get_arc()),
            Some(&reporter),
            quirks,
            CssRuleType::Style,
        );
        // Report diagnostics on every occurrence, including partial parses.
        if eligible && !reporter.failed.get() {
            if repeated {
                self.parsed = Some(Box::new(ParsedStyle {
                    base,
                    quirks,
                    declarations: declarations.clone(),
                }));
            } else {
                self.parsed = None;
                self.source.clear();
                self.source.push_str(source);
            }
        }
        declarations
    }
}
