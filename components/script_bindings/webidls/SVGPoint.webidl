/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://svgwg.org/svg2-draft/types.html#InterfaceSVGPoint
[Exposed=Window]
interface SVGPoint {
  attribute float x;
  attribute float y;
  [NewObject, Throws] SVGPoint matrixTransform(optional DOMMatrix2DInit matrix = {});
};
