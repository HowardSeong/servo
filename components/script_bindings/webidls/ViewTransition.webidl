/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://drafts.csswg.org/css-view-transitions-1/
callback ViewTransitionUpdateCallback = Promise<undefined> ();

dictionary StartViewTransitionOptions {
    ViewTransitionUpdateCallback update;
    sequence<DOMString> types = [];
};

partial interface Document {
    readonly attribute ViewTransition? activeViewTransition;
    ViewTransition startViewTransition(ViewTransitionUpdateCallback callback);
    ViewTransition startViewTransition(optional StartViewTransitionOptions options = {});
};

[Exposed=Window]
interface ViewTransition {
    readonly attribute Promise<undefined> ready;
    readonly attribute Promise<undefined> updateCallbackDone;
    readonly attribute Promise<undefined> finished;
    readonly attribute ViewTransitionTypeSet types;
    undefined skipTransition();
    undefined waitUntil(Promise<any> promise);
};

[Exposed=Window]
interface ViewTransitionTypeSet {
    setlike<DOMString>;
};
