/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use cssparser::{Parser, Token};
use servo_canvas_traits::canvas::CanvasFilter;

fn length(input: &mut Parser, em: f32) -> Option<f32> {
    match input.next().ok()? {
        Token::Number { value: 0.0, .. } => Some(0.0),
        Token::Dimension { value, unit, .. } => Some(
            value
                * match unit.to_ascii_lowercase().as_str() {
                    "px" => 1.0,
                    "em" => em,
                    "in" => 96.0,
                    "pt" => 96.0 / 72.0,
                    "pc" => 16.0,
                    "cm" => 96.0 / 2.54,
                    "mm" => 96.0 / 25.4,
                    "q" => 96.0 / 101.6,
                    _ => return None,
                },
        ),
        _ => None,
    }
}

fn function(
    name: &str,
    input: &mut Parser,
    em: f32,
    color: &mut impl FnMut(&str) -> Option<[f32; 4]>,
) -> Option<CanvasFilter> {
    use CanvasFilter::*;
    if name == "blur" {
        let radius = if input.is_exhausted() {
            0.0
        } else {
            length(input, em)?
        };
        return (radius >= 0.0 && radius.is_finite()).then_some(Blur(radius));
    }
    if name == "drop-shadow" {
        let mut paint = None;
        let mut lengths = Vec::new();
        while !input.is_exhausted() {
            let saved = input.state();
            if let Some(value) = length(input, em) {
                if !value.is_finite() || lengths.len() == 3 {
                    return None;
                }
                lengths.push(value);
            } else {
                if paint.is_some() || (!lengths.is_empty() && lengths.len() < 2) {
                    return None;
                }
                input.reset(&saved);
                let start = input.position();
                if matches!(input.next().ok()?, Token::Function(_)) {
                    input
                        .parse_nested_block(|p| {
                            while p.next_including_whitespace_and_comments().is_ok() {}
                            Ok::<_, cssparser::ParseError<()>>(())
                        })
                        .ok()?;
                }
                paint = Some(color(input.slice_from(start))?);
                if !lengths.is_empty() && !input.is_exhausted() {
                    return None;
                }
            }
        }
        let blur = lengths.get(2).copied().unwrap_or_default();
        if lengths.len() < 2 || blur < 0.0 {
            return None;
        }
        return Some(DropShadow {
            x: lengths[0],
            y: lengths[1],
            blur,
            color: paint.unwrap_or([0., 0., 0., 1.]),
        });
    }
    if name == "hue-rotate" {
        if input.is_exhausted() {
            return Some(HueRotate(0.0));
        }
        return Some(HueRotate(match input.next().ok()? {
            Token::Number { value: 0.0, .. } => 0.0,
            Token::Dimension { value, unit, .. } => match unit.to_ascii_lowercase().as_str() {
                "deg" => value.to_radians(),
                "grad" => (value * 0.9).to_radians(),
                "rad" => *value,
                "turn" => value * std::f32::consts::TAU,
                _ => return None,
            },
            _ => return None,
        }));
    }
    let value = if input.is_exhausted() {
        1.0
    } else {
        match input.next().ok()? {
            Token::Number { value, .. } => *value,
            Token::Percentage { unit_value, .. } => *unit_value,
            _ => return None,
        }
    };
    if value < 0.0 || !value.is_finite() {
        return None;
    }
    Some(match name {
        "brightness" => Brightness(value),
        "contrast" => Contrast(value),
        "saturate" => Saturate(value),
        "grayscale" => Grayscale(value.min(1.0)),
        "invert" => Invert(value.min(1.0)),
        "opacity" => Opacity(value.min(1.0)),
        "sepia" => Sepia(value.min(1.0)),
        _ => return None,
    })
}

/// Parse atomically so a bad item leaves the previous drawing state unchanged.
pub(super) fn parse(
    value: &str,
    em: f32,
    mut color: impl FnMut(&str) -> Option<[f32; 4]>,
) -> Option<Vec<CanvasFilter>> {
    let mut input = Parser::new(value);
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return input.is_exhausted().then(Vec::new);
    }
    let mut filters = Vec::new();
    while !input.is_exhausted() {
        let name = input.expect_function().ok()?.to_ascii_lowercase();
        let filter = input
            .parse_nested_block(|args| {
                function(&name, args, em, &mut color)
                    .ok_or_else(|| args.new_error_for_next_token::<()>())
            })
            .ok()?;
        filters.push(filter);
    }
    (!filters.is_empty()).then_some(filters)
}
