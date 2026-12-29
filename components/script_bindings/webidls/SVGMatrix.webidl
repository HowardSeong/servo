/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://svgwg.org/svg2-draft/types.html#InterfaceSVGMatrix
[Exposed=Window]
interface SVGMatrix {
  attribute unrestricted double a;
  attribute unrestricted double b;
  attribute unrestricted double c;
  attribute unrestricted double d;
  attribute unrestricted double e;
  attribute unrestricted double f;
  [NewObject, Throws] SVGMatrix multiply(optional DOMMatrix2DInit secondMatrix = {});
  [NewObject, Throws] SVGMatrix inverse();
  [NewObject] SVGMatrix translate(float x, float y);
  [NewObject] SVGMatrix scale(float scaleFactor);
  [NewObject] SVGMatrix scaleNonUniform(float scaleFactorX, float scaleFactorY);
  [NewObject] SVGMatrix rotate(float angle);
  [NewObject, Throws] SVGMatrix rotateFromVector(float x, float y);
  [NewObject] SVGMatrix flipX();
  [NewObject] SVGMatrix flipY();
  [NewObject] SVGMatrix skewX(float angle);
  [NewObject] SVGMatrix skewY(float angle);
};
