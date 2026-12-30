/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use app_units::Au;
use euclid::default::Transform3D;
use euclid::{Point2D, Rect};
use style_traits::CSSPixel;

/// Clip the child plane against the parent's visible rectangle. Work in
/// homogeneous coordinates so edges crossing the perspective plane do not
/// cause a division by zero or invert the visible half of the frame.
pub(super) fn clip_frame(
    child: Rect<Au, CSSPixel>,
    transform: Transform3D<f32>,
    parent: Rect<Au, CSSPixel>,
) -> Option<Rect<Au, CSSPixel>> {
    if transform == Transform3D::translation(transform.m41, transform.m42, transform.m43) {
        let offset = euclid::Vector2D::new(
            Au::from_f32_px(transform.m41),
            Au::from_f32_px(transform.m42),
        );
        let visible = child
            .to_box2d()
            .intersection_unchecked(&parent.translate(-offset).to_box2d());
        return (!visible.is_negative()).then(|| visible.to_rect());
    }

    // For z=0, X, Y and W are each linear in the local coordinates.
    let x = [transform.m11, transform.m21, transform.m41].map(f64::from);
    let y = [transform.m12, transform.m22, transform.m42].map(f64::from);
    let w = [transform.m14, transform.m24, transform.m44].map(f64::from);
    let determinant = x[0] * (y[1] * w[2] - y[2] * w[1]) - x[1] * (y[0] * w[2] - y[2] * w[0])
        + x[2] * (y[0] * w[1] - y[1] * w[0]);
    // A frame rotated edge-on has no invertible mapping to the parent.
    let axis_length = |a: f32, b: f32, c: f32| f64::from(a.hypot(b).hypot(c));
    let scale = axis_length(transform.m11, transform.m12, transform.m13)
        * axis_length(transform.m21, transform.m22, transform.m23);
    if !determinant.is_finite() || determinant.abs() <= f64::from(f32::EPSILON) * scale {
        return None;
    }

    let left = child.min_x().to_f64_px();
    let right = child.max_x().to_f64_px();
    let top = child.min_y().to_f64_px();
    let bottom = child.max_y().to_f64_px();
    let mut polygon = vec![(left, top), (right, top), (right, bottom), (left, bottom)];
    let mut clipped = Vec::with_capacity(9);
    let edge = |axis: [f64; 3], position: Au, sign: f64| {
        [0, 1, 2].map(|i| sign * (axis[i] - position.to_f64_px() * w[i]))
    };
    for [a, b, c] in [
        w,
        edge(x, parent.min_x(), 1.),
        edge(x, parent.max_x(), -1.),
        edge(y, parent.min_y(), 1.),
        edge(y, parent.max_y(), -1.),
    ] {
        let distance = |(u, v): (f64, f64)| a * u + b * v + c;
        let mut last = *polygon.last()?;
        let mut previous = distance(last);
        for &point in &polygon {
            let current = distance(point);
            if (previous >= 0.) != (current >= 0.) {
                let fraction = previous / (previous - current);
                clipped.push((
                    last.0 + (point.0 - last.0) * fraction,
                    last.1 + (point.1 - last.1) * fraction,
                ));
            }
            if current >= 0. {
                clipped.push(point);
            }
            last = point;
            previous = current;
        }
        std::mem::swap(&mut polygon, &mut clipped);
        clipped.clear();
    }
    let &(u, v) = polygon.first()?;
    let mut bounds = euclid::default::Box2D::new(Point2D::new(u, v), Point2D::new(u, v));
    for (u, v) in polygon {
        bounds.min.x = bounds.min.x.min(u);
        bounds.min.y = bounds.min.y.min(v);
        bounds.max.x = bounds.max.x.max(u);
        bounds.max.y = bounds.max.y.max(v);
    }
    Some(Rect::new(
        Point2D::new(Au::from_f64_px(bounds.min.x), Au::from_f64_px(bounds.min.y)),
        euclid::Size2D::new(
            Au::from_f64_px(bounds.width()),
            Au::from_f64_px(bounds.height()),
        ),
    ))
}
