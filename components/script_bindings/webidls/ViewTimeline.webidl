/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://drafts.csswg.org/scroll-animations-1/#viewtimeline-interface
dictionary ViewTimelineOptions {
    Element subject;
    ScrollAxis axis = "block";
    (DOMString or sequence<(DOMString or CSSNumericValue)>) inset = "auto";
};

[Exposed=Window, Pref="layout_css_scroll_driven_animations_enabled"]
interface ViewTimeline : ScrollTimeline {
    [Throws] constructor(optional ViewTimelineOptions options = {});
    readonly attribute Element? subject;
    CSSNumericValue? getCurrentTime(optional DOMString rangeName = "cover");
    readonly attribute CSSNumericValue? startOffset;
    readonly attribute CSSNumericValue? endOffset;
};
