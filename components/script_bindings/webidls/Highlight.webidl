/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://drafts.csswg.org/css-highlight-api-1/
enum HighlightType { "highlight", "spelling-error", "grammar-error" };

[Exposed=Window]
interface Highlight {
    constructor(AbstractRange... initialRanges);
    setlike<AbstractRange>;
    attribute long priority;
    attribute HighlightType type;
};
