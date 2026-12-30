/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://drafts.csswg.org/css-highlight-api-1/
[Exposed=Window]
interface HighlightRegistry {
    maplike<DOMString, Highlight>;
    sequence<HighlightHitResult> highlightsFromPoint(float x, float y, optional HighlightsFromPointOptions options = {});
};

dictionary HighlightsFromPointOptions {
    sequence<ShadowRoot> shadowRoots = [];
};

dictionary HighlightHitResult {
    required Highlight highlight;
    required sequence<AbstractRange> ranges;
};
