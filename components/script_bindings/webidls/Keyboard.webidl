/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://www.w3.org/TR/keyboard-map/
[SecureContext, Exposed=Window]
interface Keyboard : EventTarget {
  Promise<KeyboardLayoutMap> getLayoutMap();
  Promise<undefined> lock(optional sequence<DOMString> keyCodes = []);
  undefined unlock();
};

[SecureContext, Exposed=Window]
interface KeyboardLayoutMap {
  readonly maplike<DOMString, DOMString>;
};

partial interface Navigator {
  [SecureContext, SameObject] readonly attribute Keyboard keyboard;
};
