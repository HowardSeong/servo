/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSMathValueBinding::{
    CSSMathOperator, CSSMathValueMethods,
};
use crate::dom::bindings::codegen::Bindings::CSSNumericValueBinding::CSSNumericBaseType;
use crate::dom::bindings::codegen::Bindings::CSSNumericValueBinding::CSSNumericType;
use crate::dom::bindings::codegen::UnionTypes::DoubleOrCSSNumericValue as Number;
use crate::dom::types::{CSSNumericValue, CSSUnitValue, Window};
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::error::{Error, Fallible};
use script_bindings::root::DomRoot;

#[dom_struct]
pub(crate) struct CSSMathValue {
    numeric: CSSNumericValue,
    operator: CSSMathOperator,
    dimensions: Dimensions,
}

impl CSSMathValue {
    pub(super) fn new_inherited(operator: CSSMathOperator, dimensions: Dimensions) -> Self {
        Self {
            numeric: CSSNumericValue::new_inherited(),
            operator,
            dimensions,
        }
    }

    pub(super) fn combine_dimensions(
        values: &[DomRoot<CSSNumericValue>],
        operator: CSSMathOperator,
    ) -> Fallible<Dimensions> {
        let (first, rest) = values.split_first().ok_or(Error::Syntax(None))?;
        rest.iter().try_fold(first.dimension(), |current, value| {
            current.combine(value.dimension(), operator == CSSMathOperator::Product)
        })
    }

    pub(super) fn rectify(
        cx: &mut JSContext,
        window: &Window,
        value: Number,
    ) -> DomRoot<CSSNumericValue> {
        match value {
            Number::Double(number) => {
                DomRoot::upcast(CSSUnitValue::new(cx, window, None, number, "number"))
            },
            Number::CSSNumericValue(numeric) => numeric,
        }
    }
}

impl CSSMathValueMethods<crate::DomTypeHolder> for CSSMathValue {
    fn Operator(&self) -> CSSMathOperator {
        self.operator
    }
}

impl CSSMathValue {
    pub(super) fn dimensions(&self) -> Dimensions {
        self.dimensions
    }
    pub(super) fn operation(&self) -> CSSMathOperator {
        self.operator
    }
}

use CSSNumericBaseType as Base;

// Each CSS base dimension has a signed exponent. An optional percent hint
// records how percentages were resolved while combining compatible types.
#[derive(Clone, Copy, Default, JSTraceable, MallocSizeOf)]
pub(super) struct Dimensions {
    powers: [i32; 7],
    hint: Option<Base>,
}

impl Dimensions {
    pub(super) fn unit(base: Option<Base>) -> Self {
        let mut result = Self::default();
        if let Some(base) = base {
            result.powers[base as usize] = 1;
        }
        result
    }
    pub(super) fn matches_unit(self, base: Option<Base>, allow_percent: bool) -> bool {
        if let Some(hint) = self.hint {
            if !allow_percent || Some(hint) != base {
                return false;
            }
        }
        self.powers == Self::unit(base).powers
            || (allow_percent && self.powers == Self::unit(Some(Base::Percent)).powers)
    }

    pub(super) fn dictionary(self) -> CSSNumericType {
        let mut result = CSSNumericType::empty();
        let exponent = |base: Base| {
            let value = self.powers[base as usize];
            (value != 0).then_some(value)
        };
        result.length = exponent(Base::Length);
        result.angle = exponent(Base::Angle);
        result.time = exponent(Base::Time);
        result.frequency = exponent(Base::Frequency);
        result.resolution = exponent(Base::Resolution);
        result.flex = exponent(Base::Flex);
        result.percent = exponent(Base::Percent);
        result.percentHint = self.hint;
        result
    }
    pub(super) fn invert(mut self) -> Self {
        for power in &mut self.powers {
            *power = -*power;
        }
        self
    }
    fn overflow() -> Error {
        Error::Type(c"CSS numeric exponent overflow".to_owned())
    }
    fn add_power(lhs: i32, rhs: i32) -> Fallible<i32> {
        lhs.checked_add(rhs)
            .filter(|&n| n != i32::MIN)
            .ok_or_else(Self::overflow)
    }
    fn apply_hint(mut self, hint: Base) -> Fallible<Self> {
        let percent = std::mem::take(&mut self.powers[Base::Percent as usize]);
        let power = &mut self.powers[hint as usize];
        *power = Self::add_power(*power, percent)?;
        self.hint = Some(hint);
        Ok(self)
    }
    pub(super) fn combine(mut self, mut other: Self, product: bool) -> Fallible<Self> {
        let incompatible = || Error::Type(c"Incompatible CSS numeric types".to_owned());
        if let Some(hint) = self.hint.or(other.hint) {
            if other.hint.is_some_and(|h| h != hint) {
                return Err(incompatible());
            }
            self = self.apply_hint(hint)?;
            other = other.apply_hint(hint)?;
        }
        if product {
            for (power, delta) in self.powers.iter_mut().zip(other.powers) {
                *power = Self::add_power(*power, delta)?;
            }
            return Ok(self);
        }
        if self.powers == other.powers {
            return Ok(self);
        }
        if self.hint.is_none()
            && self.powers[Base::Percent as usize] != other.powers[Base::Percent as usize]
        {
            for base in [
                Base::Length,
                Base::Angle,
                Base::Time,
                Base::Frequency,
                Base::Resolution,
                Base::Flex,
            ] {
                let candidate = self.apply_hint(base)?;
                if candidate.powers == other.apply_hint(base)?.powers {
                    return Ok(candidate);
                }
            }
        }
        Err(incompatible())
    }
}

// The variadic CSS math interfaces have the same construction and live
// operand-list semantics. Only their operator and generated trait differ.
macro_rules! variadic_math {
    ($class:ident, $methods:ident, $operator:ident) => {
        impl $class {
            pub(crate) fn new(
                cx: &mut JSContext,
                window: &Window,
                proto: Option<HandleObject>,
                values: &[DomRoot<CSSNumericValue>],
            ) -> Fallible<DomRoot<Self>> {
                let dimensions =
                    CSSMathValue::combine_dimensions(values, CSSMathOperator::$operator)?;
                let array = CSSNumericArray::new(cx, window, values);
                Ok(reflect_dom_object_with_proto(
                    cx,
                    Box::new(Self {
                        math: CSSMathValue::new_inherited(CSSMathOperator::$operator, dimensions),
                        values: Dom::from_ref(&*array),
                    }),
                    window,
                    proto,
                ))
            }
        }

        impl $methods<crate::DomTypeHolder> for $class {
            fn Constructor(
                cx: &mut JSContext,
                window: &Window,
                proto: Option<HandleObject>,
                args: Vec<Number>,
            ) -> Fallible<DomRoot<Self>> {
                let values: Vec<_> = args
                    .into_iter()
                    .map(|value| CSSMathValue::rectify(cx, window, value))
                    .collect();
                Self::new(cx, window, proto, &values)
            }
            fn Values(&self) -> DomRoot<CSSNumericArray> {
                self.values.as_rooted()
            }
        }

        impl $class {
            pub(super) fn terms(&self) -> &CSSNumericArray {
                &self.values
            }
        }
    };
}
pub(super) use variadic_math;
