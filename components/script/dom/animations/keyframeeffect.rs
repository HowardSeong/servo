/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::ffi::CString;
use std::ops::ControlFlow;
use std::ptr::NonNull;
use std::sync::LazyLock;

use crate::dom::bindings::codegen::UnionTypes::UnrestrictedDoubleOrKeyframeEffectOptions;
use cssparser::Parser;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::conversions::{
    ConversionResult, FromJSValConvertible, ToJSValConvertible, jsstr_to_string,
};
use js::gc::{HandleValue, RootedVec};
use js::jsapi::{Heap, JS_GetPropertyById, JSITER_OWNONLY, JSObject};
use js::jsval::{ObjectValue, UndefinedValue};
use js::rust::{
    ForOfIterationFailure, HandleObject, IdVector, IntoHandle, IntoMutableHandle, for_of,
};
use rustc_hash::FxHashMap;
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::KeyframeEffectBinding::{
    BaseKeyframe, BasePropertyIndexedKeyframe, CompositeOperation, CompositeOperationOrAuto,
};
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::codegen::GenericUnionTypes::{
    CompositeOperationOrAutoOrCompositeOperationOrAutoSequence as Composites,
    StringOrStringSequence as Strings,
};
use script_bindings::conversions::StringificationBehavior;
use script_bindings::error::{Error, Fallible};
use script_bindings::inheritance::Castable;
use script_bindings::js::{
    GetPropertyKeys, JS_DefineProperty, JS_IdToValue, JS_NewObject, PropertyFlags,
};
use script_bindings::num::Finite;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::DomRoot;
use script_bindings::str::DOMString;
use style::parser::{Parse, ParserContext};
use style::properties::generated::PropertyDeclaration;
use style::properties::{
    Importance, LonghandId, NonCustomPropertyId, PropertyDeclarationBlock, PropertyId,
    SourcePropertyDeclaration,
};
use style::selector_parser::{PseudoElement, SelectorParser};
use style::stylesheets::CssRuleType;
use style::stylesheets::{Origin, UrlExtraData};
use style::values::specified::TimingFunction;
use style_traits::{CssWriter, ParsingMode, ToCss};

use crate::css::css::parser_context_for_document;
use crate::dom::Document;
use crate::dom::animationeffect::AnimationEffect;
use crate::dom::bindings::codegen::Bindings::KeyframeEffectBinding::{
    BaseComputedKeyframe, KeyframeEffectMethods,
};
use crate::dom::bindings::codegen::UnionTypes::StringOrTimelineRangeOffsetOrCSSNumericValue as Boundary;
use crate::dom::bindings::root::{AsHandleValue, Dom, MutNullableDom};
use crate::dom::element::Element;
use crate::dom::types::{CSSNumericValue, CSSUnitValue};
use crate::dom::viewtimeline::ViewGeometry;
use crate::dom::window::Window;
use script_bindings::codegen::GenericBindings::AnimationBinding::TimelineRangeOffset;
use style::values::specified::animation::TimelineRangeName;

/// Some valid animation targets have no layout pseudo in Stylo. Preserve their
/// identity for script without applying their declarations to the originating element.
#[derive(Clone, PartialEq, MallocSizeOf)]
pub(crate) enum AnimationPseudo {
    Styled(PseudoElement),
    Functional(String),
}

impl AnimationPseudo {
    fn parse_function(input: &str) -> Fallible<Self> {
        let mut parser = Parser::new(input);
        let name = parser
            .expect_function()
            .map_err(|_| Error::Syntax(None))?
            .to_ascii_lowercase();
        let transition = matches!(
            name.as_str(),
            "view-transition-old"
                | "view-transition-new"
                | "view-transition-group"
                | "view-transition-image-pair"
                | "view-transition-group-children"
        );
        if !transition && name != "highlight" && name != "part" {
            return Err(Error::Syntax(None));
        }
        let argument = parser
            .parse_nested_block(|args| -> Result<String, style_traits::ParseError> {
                use style_traits::ToCss;
                let mut result = String::new();
                if name == "part" {
                    loop {
                        let ident = args.expect_ident()?;
                        cssparser::serialize_identifier(ident, &mut result).unwrap();
                        if args.is_exhausted() {
                            break;
                        }
                        result.push(' ');
                    }
                } else {
                    if transition && args.try_parse(|p| p.expect_delim('*')).is_ok() {
                        result.push('*');
                    } else {
                        let excluded: &[&str] = if transition {
                            &["none", "match-element"]
                        } else {
                            &[]
                        };
                        result = style::values::CustomIdent::parse(args, excluded)?.to_css_string();
                    }
                    if transition {
                        while args.try_parse(|p| p.expect_delim('.')).is_ok() {
                            result.push('.');
                            result.push_str(
                                &style::values::CustomIdent::parse(args, &[])?.to_css_string(),
                            );
                        }
                    }
                }
                Ok(result)
            })
            .map_err(|_| Error::Syntax(None))?;
        parser.expect_exhausted().map_err(|_| Error::Syntax(None))?;
        Ok(Self::Functional(format!("::{name}({argument})")))
    }
}

/// <https://drafts.csswg.org/web-animations-1/#keyframeeffect>
#[dom_struct]
pub(crate) struct KeyframeEffect {
    animationeffect: AnimationEffect,
    composite: std::cell::Cell<CompositeOperation>,

    /// <https://drafts.csswg.org/web-animations-1/#effect-target-target-element>
    #[no_trace]
    pseudo: DomRefCell<Option<AnimationPseudo>>,
    target_element: MutNullableDom<Element>,

    /// <https://drafts.csswg.org/web-animations-1/#keyframe>
    keyframes: DomRefCell<Vec<Keyframe>>,
}

impl KeyframeEffect {
    pub(crate) fn new_inherited(window: &Window) -> Self {
        Self {
            animationeffect: AnimationEffect::new_inherited(window),
            composite: std::cell::Cell::new(CompositeOperation::Replace),
            target_element: Default::default(),
            pseudo: Default::default(),
            keyframes: Default::default(),
        }
    }

    fn new_with_proto(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
    ) -> DomRoot<Self> {
        reflect_dom_object_with_proto(cx, Box::new(Self::new_inherited(window)), window, proto)
    }

    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<Self> {
        Self::new_with_proto(cx, window, None)
    }
}

impl KeyframeEffect {
    pub(crate) fn parse_pseudo_element(
        document: &crate::dom::document::Document,
        value: Option<DOMString>,
    ) -> Fallible<Option<AnimationPseudo>> {
        use selectors::Parser as _;
        use selectors::parser::is_css2_pseudo_element;
        value
            .map(|value| {
                let text = value.str();
                let name = text
                    .strip_prefix("::")
                    .or_else(|| {
                        text.strip_prefix(':')
                            .filter(|name| is_css2_pseudo_element(name))
                    })
                    .ok_or(Error::Syntax(None))?;
                if name.contains('(') {
                    return AnimationPseudo::parse_function(name);
                }
                SelectorParser {
                    stylesheet_origin: Origin::Author,
                    namespaces: &Default::default(),
                    url_data: &UrlExtraData(document.url().get_arc()),
                    for_supports_rule: false,
                }
                .parse_pseudo_element(name)
                .map(AnimationPseudo::Styled)
                .map_err(|_| Error::Syntax(None))
            })
            .transpose()
    }

    pub(crate) fn set_view_transition_frames(
        &self,
        document: &Document,
        target: &Element,
        name: &str,
        from: [f64; 4],
        to: [f64; 4],
    ) {
        let url = document.url().into_url().into();
        let mut context =
            parser_context_for_document(document, CssRuleType::Style, ParsingMode::DEFAULT, &url);
        self.target_element.set(Some(target));
        *self.pseudo.borrow_mut() = Some(AnimationPseudo::Functional(format!(
            "::view-transition-group({name})"
        )));
        *self.keyframes.borrow_mut() = [from, to]
            .into_iter()
            .enumerate()
            .map(|(index, [x, y, width, height])| {
                let offset = Finite::wrap(index as f64);
                let values = [
                    (LonghandId::Width, format!("{width}px")),
                    (LonghandId::Height, format!("{height}px")),
                    (LonghandId::Transform, format!("translate({x}px, {y}px)")),
                ];
                let declarations = values
                    .into_iter()
                    .filter_map(|(id, value)| {
                        parse_single_property_declaration(
                            PropertyId::NonCustom(id.into()),
                            &value,
                            &mut context,
                        )
                    })
                    .collect();
                Keyframe {
                    offset: Some(offset),
                    named_offset: None,
                    computed_offset: offset,
                    easing_function: DOMString::from("linear"),
                    composite: CompositeOperationOrAuto::Auto,
                    declarations,
                }
            })
            .collect();
    }

    pub(crate) fn set_css_frames(
        &self,
        target: &Element,
        pseudo: Option<PseudoElement>,
        frames: Vec<style::animation::ScriptKeyframe>,
        transition: bool,
        composition: style::values::computed::AnimationComposition,
    ) {
        use style::properties::PropertyDeclarationId;
        use style::values::computed::AnimationComposition;
        self.composite.set(match composition {
            AnimationComposition::Replace => CompositeOperation::Replace,
            AnimationComposition::Add => CompositeOperation::Add,
            AnimationComposition::Accumulate => CompositeOperation::Accumulate,
        });
        self.target_element.set(Some(target));
        *self.pseudo.borrow_mut() = pseudo.map(AnimationPseudo::Styled);
        *self.keyframes.borrow_mut() = frames
            .into_iter()
            .map(|frame| {
                let offset = Finite::wrap(frame.offset);
                let declarations = frame
                    .values
                    .into_iter()
                    .map(|value| {
                        let property_id = match value.id() {
                            PropertyDeclarationId::Longhand(id) => PropertyId::NonCustom(id.into()),
                            PropertyDeclarationId::Custom(name) => PropertyId::Custom(name.clone()),
                        };
                        let mut block = PropertyDeclarationBlock::new();
                        block.push(value.uncompute(), Importance::Normal);
                        KeyframePropertyDeclaration { property_id, block }
                    })
                    .collect();
                Keyframe {
                    offset: frame.range_name.is_none().then_some(offset),
                    named_offset: frame.range_name.map(|name| NamedOffset {
                        name,
                        fraction: frame.offset,
                    }),
                    computed_offset: offset,
                    easing_function: if transition {
                        "linear".into()
                    } else {
                        frame.easing.to_css_string().into()
                    },
                    composite: match frame.composition {
                        Some(AnimationComposition::Replace) => CompositeOperationOrAuto::Replace,
                        Some(AnimationComposition::Add) => CompositeOperationOrAuto::Add,
                        Some(AnimationComposition::Accumulate) => {
                            CompositeOperationOrAuto::Accumulate
                        },
                        None => CompositeOperationOrAuto::Auto,
                    },
                    declarations,
                }
            })
            .collect();
    }

    pub(crate) fn animated_properties(
        &self,
        writing_mode: style::logical_geometry::WritingMode,
    ) -> rustc_hash::FxHashSet<style::properties::OwnedPropertyDeclarationId> {
        let mut properties = rustc_hash::FxHashSet::default();
        for frame in self.keyframes.borrow().iter() {
            for property in &frame.declarations {
                for declaration in property.block.declarations() {
                    properties.insert(declaration.id().to_physical(writing_mode).to_owned());
                }
            }
        }
        properties
    }

    pub(crate) fn same_pseudo(&self, other: &Self) -> bool {
        self.matches_pseudo(other.pseudo.borrow().as_ref())
    }

    pub(crate) fn matches_pseudo(&self, pseudo: Option<&AnimationPseudo>) -> bool {
        self.pseudo.borrow().as_ref() == pseudo
    }

    pub(crate) fn untrack(&self, cx: &mut JSContext, order: u64) {
        if let Some(target) = self.target_element.get() {
            target.update_relevant_animation(cx.no_gc(), order, None);
        }
    }
}

impl KeyframeEffectMethods<crate::DomTypeHolder> for KeyframeEffect {
    fn Composite(&self) -> CompositeOperation {
        self.composite.get()
    }

    fn SetComposite(&self, cx: &mut JSContext, value: CompositeOperation) {
        self.composite.set(value);
        self.animationeffect.resample(cx);
    }

    fn GetPseudoElement(&self) -> Option<DOMString> {
        self.pseudo.borrow().as_ref().map(|pseudo| match pseudo {
            AnimationPseudo::Styled(value) => cssparser::ToCss::to_css_string(value).into(),
            AnimationPseudo::Functional(value) => value.clone().into(),
        })
    }
    fn SetPseudoElement(&self, cx: &mut JSContext, value: Option<DOMString>) -> Fallible<()> {
        let effect = self.upcast::<AnimationEffect>();
        let parsed = Self::parse_pseudo_element(&effect.window().Document(), value)?;
        *self.pseudo.borrow_mut() = parsed;
        effect.resample(cx);
        Ok(())
    }
    fn GetTarget(&self) -> Option<DomRoot<Element>> {
        self.target_element.get()
    }
    fn SetTarget(&self, cx: &mut JSContext, target: Option<&Element>) {
        let effect = self.upcast::<AnimationEffect>();
        if let Some(order) = effect.owner_order() {
            self.untrack(cx, order);
            self.apply_sample(cx, order, None);
        }
        self.target_element.set(target);
        effect.resample(cx);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-keyframeeffect>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        _: Option<HandleObject>,
        target: Option<&Element>,
        keyframes: *mut JSObject,
        options: UnrestrictedDoubleOrKeyframeEffectOptions,
    ) -> Fallible<DomRoot<KeyframeEffect>> {
        // Creating the reflector can move the JS object before SetKeyframes
        // roots its input. Keep the original argument traced across allocation.
        rooted!(&in(cx) let keyframes = keyframes);
        // Step 1. Create a new KeyframeEffect object, effect.
        let effect = KeyframeEffect::new(cx, window);

        // Step 2. Set the target element of effect to target.
        effect.target_element.set(target);

        use script_bindings::codegen::GenericBindings::AnimationEffectBinding::OptionalEffectTiming;
        use script_bindings::codegen::GenericUnionTypes::UnrestrictedDoubleOrString;
        let timing = match options {
            UnrestrictedDoubleOrKeyframeEffectOptions::UnrestrictedDouble(duration) => {
                OptionalEffectTiming {
                    duration: Some(UnrestrictedDoubleOrString::UnrestrictedDouble(duration)),
                    ..Default::default()
                }
            },
            UnrestrictedDoubleOrKeyframeEffectOptions::KeyframeEffectOptions(options) => {
                effect.composite.set(options.composite);
                effect.SetPseudoElement(cx, options.pseudoElement)?;
                let timing = options.parent;
                OptionalEffectTiming {
                    delay: timing.delay,
                    endDelay: timing.endDelay,
                    iterations: Some(timing.iterations),
                    iterationStart: Some(timing.iterationStart),
                    fill: Some(timing.fill),
                    duration: Some(timing.duration),
                    direction: Some(timing.direction),
                    easing: Some(timing.easing),
                }
            },
        };
        effect
            .upcast::<AnimationEffect>()
            .update_the_timing_properties(&timing)?;

        // Step 7. Initialize the set of keyframes by performing the procedure defined for setKeyframes()
        // passing keyframes as the input.
        effect.SetKeyframes(cx, keyframes.get())?;

        Ok(effect)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-getkeyframes>
    fn GetKeyframes(
        &self,
        cx: &mut JSContext,
        result: &mut RootedVec<'_, Box<Heap<*mut JSObject>>>,
    ) -> Fallible<()> {
        let window = self.upcast::<AnimationEffect>().window();

        // Step 1. Let result be an empty sequence of objects.
        debug_assert!(result.is_empty());

        // Step 2. Let keyframes be one of the following:
        // If this keyframe effect is associated with a CSSAnimation, and its keyframes have not been replaced
        // by a successful call to setKeyframes(),
        // the computed keyframes for this keyframe effect.
        // Otherwise,
        // the result of applying the procedure compute missing keyframe offsets to the keyframes for this keyframe effect.
        let range = self.keyframe_range(cx);
        let keyframes = self.keyframes.borrow();

        // Step 3. For each keyframe in keyframes perform the following steps:
        for keyframe in keyframes.iter() {
            // Step 3.1 Initialize a dictionary object, output keyframe, using the following definition:
            let base_keyframe = BaseComputedKeyframe {
                composite: keyframe.composite,
                offset: keyframe.offset,
                computedOffset: keyframe.resolved_offset(range.as_ref()),
                easing: keyframe.easing_function.clone(),
            };
            rooted!(&in(cx) let mut output_keyframe = JS_NewObject(cx, None));
            base_keyframe.to_jsobject(cx, output_keyframe.handle_mut());

            if let Some(named) = keyframe.named_offset {
                let unit = CSSUnitValue::new(
                    cx,
                    &window,
                    None,
                    Finite::new(named.fraction * 100.).ok_or_else(invalid_offset)?,
                    "percent",
                );
                let offset = TimelineRangeOffset::<crate::DomTypeHolder> {
                    rangeName: Some(Some(named.name.to_css_string().into())),
                    offset: Some(Dom::from_ref(unit.upcast::<CSSNumericValue>())),
                };
                rooted!(&in(cx) let mut value=UndefinedValue());
                offset.to_jsval(cx, value.handle_mut());
                if !JS_DefineProperty(
                    cx,
                    output_keyframe.handle(),
                    c"offset",
                    value.handle(),
                    PropertyFlags::ENUMERABLE
                        | PropertyFlags::WRITABLE
                        | PropertyFlags::CONFIGURABLE,
                ) {
                    return Err(Error::JSFailed);
                }
            }

            // Step 3.3 For each animation property-value pair declaration in keyframe, perform the following steps:
            for property_value_pair in &keyframe.declarations {
                debug_assert!(property_value_pair.property_id.is_animatable());

                // Step 3.3.1 Let property name be the result of applying the animation property name to IDL attribute
                // name algorithm to the property name of declaration.
                let mut property_name = String::new();
                let mut writer = CssWriter::new(&mut property_name);
                if property_value_pair.property_id.to_css(&mut writer).is_err() {
                    continue;
                }
                let property_name = animation_property_name_to_idl_attribute_name(&property_name);

                // Step 3.3.2 Let IDL value be the result of serializing the property value of declaration
                // by passing declaration to the algorithm to serialize a CSS value [CSSOM].
                let mut value_string = String::new();
                let is_single_value_value_to_css = {
                    let mut layout = window.layout_mut();
                    property_value_pair.block.single_value_to_css(
                        &property_value_pair.property_id,
                        &mut value_string,
                        None,
                        layout.stylist_mut(),
                    )
                };
                if is_single_value_value_to_css.is_err() {
                    continue;
                }

                // Step 3.3.3 Let value be the result of converting IDL value to an ECMAScript String value.
                rooted!(&in(cx) let mut value = UndefinedValue());
                value_string.to_jsval(cx, value.handle_mut());

                // Step 3.3.4 Call the [[DefineOwnProperty]] internal method on output keyframe with property
                // name property name, Property Descriptor { [[Writable]]: true, [[Enumerable]]: true, [[Configurable]]:
                // true, [[Value]]: value } and Boolean flag false.
                let Ok(property_name) = CString::new(property_name) else {
                    continue;
                };

                let success = JS_DefineProperty(
                    cx,
                    output_keyframe.handle(),
                    &property_name,
                    value.handle(),
                    PropertyFlags::ENUMERABLE
                        | PropertyFlags::WRITABLE
                        | PropertyFlags::CONFIGURABLE,
                );
                if !success {
                    if cfg!(debug_assertions) {
                        unreachable!("Setting a property on output_keyframe should never fail");
                    }
                    return Err(Error::Operation(None));
                }
            }

            // Step 3.4 Append output keyframe to result.
            result.push(Heap::boxed(output_keyframe.get()))
        }

        // Step 4. Return result.
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-setkeyframes>
    fn SetKeyframes(&self, cx: &mut JSContext, keyframes: *mut JSObject) -> Fallible<()> {
        // > This effect’s set of keyframes is replaced with the result of performing the procedure to
        // > process a keyframes argument. If that procedure throws an exception, this effect’s
        // > keyframes are not modified.
        let document = self.upcast::<AnimationEffect>().window().Document();
        let mut frames = process_a_keyframes_argument(cx, &document, keyframes)?;
        compute_offsets(&mut frames)?;
        *self.keyframes.safe_borrow_mut(cx.no_gc()) = frames;
        self.upcast::<AnimationEffect>().resample(cx);
        Ok(())
    }
}

/// <https://drafts.csswg.org/web-animations-1/#process-a-keyframes-argument>
fn process_a_keyframes_argument(
    cx: &mut JSContext,
    document: &Document,
    keyframes: *mut JSObject,
) -> Fallible<Vec<Keyframe>> {
    // Step 1. If object is null, return an empty sequence of keyframes.
    if keyframes.is_null() {
        return Ok(Vec::new());
    }

    // Step 2. Let processed keyframes be an empty sequence of keyframes.

    // Step 3. Let method be the result of GetMethod(object, @@iterator).
    // Step 4. Check the completion record of method.
    // Step 5. Perform the steps corresponding to the first matching condition below:
    rooted!(&in(cx) let iterable = ObjectValue(keyframes));
    let mut keyframes = Vec::new();
    let result = for_of(cx, iterable.handle(), |cx, iterator_element| {
        // Step 5.3.4 Let nextItem be IteratorValue(next).
        // Step 5.3.5 Check the completion record of nextItem.
        // Note: This happens inside the "for_of" call.

        // Step 5.3.6 If Type(nextItem) is not Undefined, Null or Object, then throw a TypeError
        // and abort these steps.
        if !iterator_element.is_null_or_undefined() && !iterator_element.is_object() {
            return Err(ForOfIterationFailure::Other(Error::Type(
                c"Keyframe must be an object, null or undefined".to_owned(),
            )));
        }

        // Step 5.3.7 Append to processed keyframes the result of running the procedure to process a
        // keyframe-like object passing nextItem as the keyframe input with the allow lists flag set to false.
        keyframes.push(process_a_keyframe_like_object(
            cx,
            document,
            iterator_element,
        )?);

        Ok(ControlFlow::Continue(()))
    });
    match result {
        Ok(()) => {
            // Finish iterator and getter side effects before validating easings.
            let url = document.url().into_url().into();
            let context = parser_context_for_document(
                document,
                CssRuleType::Style,
                ParsingMode::DEFAULT,
                &url,
            );
            for frame in &mut keyframes {
                frame.easing_function = parse_easing(&context, &frame.easing_function)?;
            }
            Ok(keyframes)
        },
        Err(ForOfIterationFailure::ValueIsNotIterable) => {
            indexed_frames(cx, document, iterable.handle())
        },
        Err(ForOfIterationFailure::JSFailed) => Err(Error::JSFailed),
        Err(ForOfIterationFailure::Other(error)) => Err(error),
    }
}

/// <https://drafts.csswg.org/web-animations-1/#keyframe>
#[derive(JSTraceable, MallocSizeOf)]
struct Keyframe {
    offset: Option<Finite<f64>>,
    #[no_trace]
    #[ignore_malloc_size_of = "Inline enum and percentage"]
    named_offset: Option<NamedOffset>,
    computed_offset: Finite<f64>,
    easing_function: DOMString,
    composite: CompositeOperationOrAuto,
    declarations: Vec<KeyframePropertyDeclaration>,
}

#[derive(JSTraceable, MallocSizeOf)]
struct KeyframePropertyDeclaration {
    #[no_trace]
    property_id: PropertyId,
    /// The block is known to only contain declarations for `property_id`. There might
    /// be more than one value if `property_id` is a shorthand.
    #[no_trace]
    block: PropertyDeclarationBlock,
}

/// <https://drafts.csswg.org/web-animations-1/#process-a-keyframe-like-object>
fn process_a_keyframe_like_object(
    cx: &mut JSContext,
    document: &Document,
    keyframe_input: HandleValue,
) -> Fallible<Keyframe> {
    let Ok(keyframe_output) =
        script_bindings::trace::RootedTraceableBox::<BaseKeyframe>::from_jsval(
            cx,
            keyframe_input,
            (),
        )
    else {
        return Err(Error::JSFailed);
    };
    let ConversionResult::Success(keyframe_output) = keyframe_output else {
        return Err(Error::Type(c"Invalid keyframe".to_owned()));
    };
    let urlextradata = document.url().into_url().into();
    let mut parser_context = parser_context_for_document(
        document,
        CssRuleType::Style,
        ParsingMode::DEFAULT,
        &urlextradata,
    );
    let parsed = parse_input_offset(
        cx,
        &parser_context,
        keyframe_output.offset.as_handle_value(),
    )?;
    let mut keyframe_output = Keyframe {
        offset: parsed.number,
        named_offset: parsed.named,
        computed_offset: Default::default(),
        easing_function: keyframe_output.easing.clone(),
        composite: keyframe_output.composite,
        declarations: Vec::new(),
    };

    // Step 2. If keyframe input is null or undefined, return keyframe output.
    if keyframe_input.is_null_or_undefined() {
        return Ok(keyframe_output);
    }

    // From Step 3 onwards our implementation diverges from the specification. The spec
    // wants us to build a list of animatable CSS properties and a list of properties on
    // the object, then compute the union between the two.
    //
    // Instead, we iterate over all properties on the object and then check if they correspond
    // to an animatable property.
    rooted!(&in(cx) let object = keyframe_input.to_object());

    keyframe_output.declarations =
        property_values(cx, object.handle(), &mut parser_context, false)?
            .into_iter()
            .flatten()
            .flatten()
            .collect();

    // Step 7. Return keyframe output.
    Ok(keyframe_output)
}

/// Implements Step 2-6 of  <https://drafts.csswg.org/web-animations-1/#process-a-keyframe-like-object>.
#[expect(unsafe_code)]
fn property_values(
    cx: &mut JSContext,
    object: HandleObject,
    parser_context: &mut ParserContext<'_>,
    allow_lists: bool,
) -> Fallible<Vec<Vec<Option<KeyframePropertyDeclaration>>>> {
    // The spec tells us to iterate over all animatable properties and see if they're defined
    // on the object. Instead we can iterate over the own properties of the object and see
    // if they're animated properties, that's easier.
    let mut ids = IdVector::new(cx);
    if !GetPropertyKeys(cx, object, JSITER_OWNONLY, ids.handle_mut()) {
        return Err(Error::JSFailed);
    }

    let mut declarations = Vec::with_capacity(ids.len());
    let mut names = Vec::new();
    for (index, id) in ids.iter().enumerate() {
        rooted!(&in(cx) let id = *id);

        // See if the id for the current property on the object represents a animatable CSS property.
        if !id.is_string() {
            continue;
        }
        rooted!(&in(cx) let mut key_value = UndefinedValue());
        if !JS_IdToValue(cx, id.handle().get(), key_value.handle_mut()) {
            continue;
        }
        rooted!(&in(cx) let js_string = key_value.to_string());
        let Some(js_string) = NonNull::new(js_string.get()) else {
            continue;
        };
        let property_name = unsafe { jsstr_to_string(cx, js_string) };

        names.push((property_name, index));
    }
    names.sort_unstable();
    for (property_name, index) in names {
        rooted!(&in(cx) let id = ids[index]);
        let property_id = if property_name.starts_with("--") {
            let Ok(id) = PropertyId::parse(&property_name, parser_context) else {
                continue;
            };
            id
        } else {
            let Some(id) = lookup_css_property_by_idl_attribute_name(&property_name) else {
                continue;
            };
            PropertyId::NonCustom(id)
        };
        debug_assert!(property_id.is_animatable());

        // Step 6.1 Let raw value be the result of calling the [[Get]] internal method on keyframe input,
        // with property name as the property key and keyframe input as the receiver.
        // Step 6.2 Check the completion record of raw value.
        rooted!(&in(cx) let mut property_value = UndefinedValue());
        if !unsafe {
            JS_GetPropertyById(
                cx.raw_cx(),
                object.into_handle(),
                id.handle().into_handle(),
                property_value.handle_mut().into_handle_mut(),
            )
        } {
            return Err(Error::JSFailed);
        }
        let values = if allow_lists {
            match Strings::from_jsval(cx, property_value.handle(), ())
                .map_err(|_| Error::JSFailed)?
            {
                ConversionResult::Success(Strings::String(value)) => vec![value],
                ConversionResult::Success(Strings::StringSequence(values)) => values,
                ConversionResult::Failure(_) => {
                    return Err(Error::Type(c"Invalid keyframe property".to_owned()));
                },
            }
        } else {
            match DOMString::from_jsval(
                cx,
                property_value.handle(),
                StringificationBehavior::Default,
            )
            .map_err(|_| Error::JSFailed)?
            {
                ConversionResult::Success(value) => vec![value],
                ConversionResult::Failure(_) => {
                    return Err(Error::Type(c"Invalid keyframe property".to_owned()));
                },
            }
        };
        declarations.push(
            values
                .into_iter()
                .map(|value| {
                    parse_single_property_declaration(
                        property_id.clone(),
                        &value.str(),
                        parser_context,
                    )
                })
                .collect(),
        );
    }
    Ok(declarations)
}

/// Parses `input` as a value for `property`, returning `None` on failure.
fn parse_single_property_declaration(
    property: PropertyId,
    input: &str,
    parser_context: &mut ParserContext<'_>,
) -> Option<KeyframePropertyDeclaration> {
    let mut declaration = SourcePropertyDeclaration::default();
    let mut parser = Parser::new(input);

    // TODO: Consider reporting parse errors somewhere useful, like the devtools console.
    parser
        .parse_entirely(|parser| {
            PropertyDeclaration::parse_into(
                &mut declaration,
                property.clone(),
                parser_context,
                parser,
            )
        })
        .ok()?;

    let mut block = PropertyDeclarationBlock::new();
    block.extend(declaration.drain(), Importance::Normal);

    Some(KeyframePropertyDeclaration {
        property_id: property,
        block,
    })
}

/// This is the inverse of <https://drafts.csswg.org/web-animations-1/#animation-property-name-to-idl-attribute-name>.
fn lookup_css_property_by_idl_attribute_name(attribute_name: &str) -> Option<NonCustomPropertyId> {
    if attribute_name == "float" {
        return None;
    }

    // Step 2. If property refers to the CSS float property, return the string "cssFloat".
    if attribute_name == "cssFloat" {
        return Some(LonghandId::Float.into());
    }

    // Step 3. If property refers to the CSS offset property, return the string "cssOffset".
    // NOTE: "offset" is not supported yet.

    // Step 4. Otherwise, return the result of applying the CSS property to IDL attribute algorithm
    // [CSSOM] to property.
    static IDL_ATTRIBUTE_TO_ANIMATED_PROPERTY_LOOKUP_TABLE: LazyLock<
        FxHashMap<String, NonCustomPropertyId>,
    > = LazyLock::new(|| {
        log::debug!("Initializing map from IDL attribute names to CSS properties");

        NonCustomPropertyId::iter()
            .filter(|non_custom_property| non_custom_property.is_animatable())
            .filter(|non_custom_property| {
                non_custom_property
                    .to_property_id()
                    .enabled_for_all_content()
            })
            .map(|non_custom_property| {
                let idl_attribute_name =
                    animation_property_name_to_idl_attribute_name(non_custom_property.name());
                (idl_attribute_name, non_custom_property)
            })
            .collect()
    });
    IDL_ATTRIBUTE_TO_ANIMATED_PROPERTY_LOOKUP_TABLE
        .get(attribute_name)
        .copied()
}

/// <https://drafts.csswg.org/web-animations-1/#animation-property-name-to-idl-attribute-name>
///
/// # Panics
/// Panics when the property name is empty or consists only of `-` characters.
/// In general it is assumed that `property_name` is a CSS property.
fn animation_property_name_to_idl_attribute_name(property_name: &str) -> String {
    if property_name.starts_with("--") {
        return property_name.to_owned();
    }
    if property_name == "float" {
        return "cssFloat".to_owned();
    }
    let mut idl_attribute_name = String::with_capacity(property_name.len());

    let mut chunks = property_name.split('-');
    let Some(first_chunk) = chunks.next() else {
        unreachable!("CSS property name should not consist only of dashes");
    };
    idl_attribute_name.push_str(first_chunk);
    for chunk in chunks {
        let mut characters = chunk.chars();
        let Some(to_capitalize) = characters.next() else {
            continue;
        };
        idl_attribute_name.push(to_capitalize.to_ascii_uppercase());
        idl_attribute_name.push_str(characters.as_str());
    }

    idl_attribute_name
}

#[derive(Clone, Copy)]
struct NamedOffset {
    name: TimelineRangeName,
    fraction: f64,
}

#[derive(Default)]
struct ParsedOffset {
    number: Option<Finite<f64>>,
    named: Option<NamedOffset>,
}

fn invalid_offset() -> Error {
    Error::Type(c"Invalid keyframe offset".to_owned())
}

fn parse_input_offset(
    cx: &mut JSContext,
    context: &ParserContext<'_>,
    value: HandleValue,
) -> Fallible<ParsedOffset> {
    if value.is_null_or_undefined() {
        return Ok(ParsedOffset::default());
    }
    let ConversionResult::Success(boundary) =
        Boundary::from_jsval(cx, value, ()).map_err(|_| Error::JSFailed)?
    else {
        return Err(invalid_offset());
    };
    let text: DOMString = match boundary {
        Boundary::String(text) => text,
        Boundary::TimelineRangeOffset(dict) => {
            let name = dict
                .rangeName
                .as_ref()
                .and_then(|name| name.as_ref())
                .ok_or_else(invalid_offset)?;
            let unit = dict
                .offset
                .as_deref()
                .and_then(|v| v.downcast::<CSSUnitValue>())
                .ok_or_else(invalid_offset)?;
            format!("{} {}", name, unit.serialize()).into()
        },
        Boundary::CSSNumericValue(value) => value
            .downcast::<CSSUnitValue>()
            .ok_or_else(invalid_offset)?
            .serialize(),
    };
    let input = text.str();
    let mut parser = Parser::new(&input);
    if let Ok(name) = parser.try_parse(TimelineRangeName::parse) {
        let fraction = parser
            .parse_entirely(|p| style::values::specified::Percentage::parse(context, p))
            .ok()
            .and_then(|percent| percent.resolve())
            .map(f64::from)
            .filter(|v| v.is_finite())
            .ok_or_else(invalid_offset)?;
        return Ok(ParsedOffset {
            number: None,
            named: Some(NamedOffset { name, fraction }),
        });
    }
    Ok(ParsedOffset {
        number: Some(parse_offset(context, &text)?),
        named: None,
    })
}

type KeyframeRange = (ViewGeometry, f64, f64);
impl Keyframe {
    fn resolved_offset(&self, range: Option<&KeyframeRange>) -> Option<Finite<f64>> {
        let Some(named) = self.named_offset else {
            return Some(self.computed_offset);
        };
        let (view, start, end) = range?;
        let (a, b) = view.interval(named.name);
        Finite::new((a + (b - a) * named.fraction - start) / (end - start))
    }
}

impl KeyframeEffect {
    fn keyframe_range(&self, cx: &mut JSContext) -> Option<KeyframeRange> {
        if !self
            .keyframes
            .borrow()
            .iter()
            .any(|frame| frame.named_offset.is_some())
        {
            return None;
        }
        self.animationeffect
            .associated_animation()?
            .keyframe_range(cx)
    }
}

// A string offset may be a number or percentage, including math functions
// that are resolvable without the target's computed style.
fn parse_offset(context: &ParserContext<'_>, input: &DOMString) -> Fallible<Finite<f64>> {
    use style::values::specified::{Number, Percentage};
    let text = input.str();
    let mut parser = Parser::new(&text);
    let value = parser
        .try_parse(|p| p.parse_entirely(|p| Number::parse(context, p)))
        .ok()
        .and_then(|number| number.resolve())
        .or_else(|| {
            parser
                .parse_entirely(|p| Percentage::parse(context, p))
                .ok()
                .and_then(|percent| percent.resolve())
        });
    // Avoid rounding ordinary double offsets through Stylo's CSS float.
    value
        .and_then(|value| Finite::new(text.trim().parse::<f64>().unwrap_or(f64::from(value))))
        .ok_or_else(|| Error::Type(c"Invalid keyframe offset".to_owned()))
}

fn parse_easing(context: &ParserContext<'_>, text: &DOMString) -> Fallible<DOMString> {
    let value = text.str();
    Parser::new(&value)
        .parse_entirely(|input| TimingFunction::parse(context, input))
        .map(|function| function.to_css_string().into())
        .map_err(|_| Error::Type(c"Invalid keyframe easing".to_owned()))
}

// https://drafts.csswg.org/web-animations-1/#compute-missing-keyframe-offsets
fn compute_offsets(frames: &mut [Keyframe]) -> Fallible<()> {
    // Range-relative offsets do not participate in spacing ordinary keyframes.
    let mut frames: Vec<_> = frames
        .iter_mut()
        .filter(|f| f.named_offset.is_none())
        .collect();
    if frames.is_empty() {
        return Ok(());
    }
    let last = frames.len() - 1;
    let mut previous = 0.;
    let mut anchor = 0;
    for index in 0..=last {
        let value = match frames[index].offset {
            Some(value) => *value,
            None if index == last => 1.,
            None if index == 0 => 0.,
            None => continue,
        };
        if value < previous || value > 1. {
            return Err(Error::Type(
                c"Keyframe offsets must be ordered and in [0, 1]".to_owned(),
            ));
        }
        frames[index].computed_offset = Finite::wrap(value);
        for position in anchor + 1..index {
            let fraction = (position - anchor) as f64 / (index - anchor) as f64;
            frames[position].computed_offset =
                Finite::wrap(previous + (value - previous) * fraction);
        }
        anchor = index;
        previous = value;
    }
    Ok(())
}

// Property-indexed keyframes space each property's values independently,
// then merge coincident positions before applying explicit offsets.
fn indexed_frames(
    cx: &mut JSContext,
    document: &Document,
    input: HandleValue,
) -> Fallible<Vec<Keyframe>> {
    let ConversionResult::Success(options) = script_bindings::trace::RootedTraceableBox::<
        BasePropertyIndexedKeyframe,
    >::from_jsval(cx, input, ())
    .map_err(|_| Error::JSFailed)?
    else {
        return Err(Error::Type(c"Invalid keyframe options".to_owned()));
    };
    let mut easings = match options.easing.clone() {
        Some(Strings::String(value)) => vec![value],
        Some(Strings::StringSequence(values)) => values,
        None => vec![],
    };
    let mut composites = match options.composite.as_ref() {
        Some(Composites::CompositeOperationOrAuto(value)) => vec![*value],
        Some(Composites::CompositeOperationOrAutoSequence(values)) => values.clone(),
        None => vec![],
    };
    let url = document.url().into_url().into();
    let mut context =
        parser_context_for_document(document, CssRuleType::Style, ParsingMode::DEFAULT, &url);
    rooted!(&in(cx) let object=input.to_object());
    let properties = property_values(cx, object.handle(), &mut context, true)?;
    let input_offset = options.offset.as_handle_value();
    let mut offsets = Vec::new();
    if input_offset.is_object() {
        match for_of(cx, input_offset, |cx, value| {
            offsets.push(parse_input_offset(cx, &context, value)?);
            Ok(ControlFlow::Continue(()))
        }) {
            Ok(()) => {},
            Err(ForOfIterationFailure::ValueIsNotIterable) => {
                offsets.push(parse_input_offset(cx, &context, input_offset)?)
            },
            Err(ForOfIterationFailure::JSFailed) => return Err(Error::JSFailed),
            Err(ForOfIterationFailure::Other(error)) => return Err(error),
        }
    } else if !input_offset.is_null_or_undefined() {
        offsets.push(parse_input_offset(cx, &context, input_offset)?);
    }
    for easing in &mut easings {
        *easing = parse_easing(&context, easing)?;
    }
    if easings.is_empty() {
        easings.push("linear".into());
    }
    if composites.is_empty() {
        composites.push(CompositeOperationOrAuto::Auto);
    }
    let mut slots = Vec::new();
    for list in properties {
        let count = list.len();
        for (position, declaration) in list.into_iter().enumerate() {
            let offset = if count == 1 {
                1.
            } else {
                position as f64 / (count - 1) as f64
            };
            slots.push((offset, declaration));
        }
    }
    slots.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut frames = Vec::new();
    for group in slots.chunk_by_mut(|a, b| a.0 == b.0) {
        let index = frames.len();
        frames.push(Keyframe {
            offset: offsets.get(index).and_then(|o| o.number),
            named_offset: offsets.get(index).and_then(|o| o.named),
            computed_offset: Finite::wrap(group[0].0),
            easing_function: easings[index % easings.len()].clone(),
            composite: composites[index % composites.len()],
            declarations: group
                .iter_mut()
                .filter_map(|(_, value)| value.take())
                .collect(),
        });
    }
    Ok(frames)
}

impl KeyframeEffect {
    pub(crate) fn apply_sample(&self, cx: &mut JSContext, order: u64, progress: Option<f64>) {
        let Some(target) = self.target_element.get() else {
            return;
        };
        let pseudo = match self.pseudo.borrow().as_ref() {
            Some(AnimationPseudo::Styled(value)) => Some(value.clone()),
            Some(AnimationPseudo::Functional(_)) => {
                target.set_animation_sample(cx.no_gc(), order, None, false, None);
                return;
            },
            None => None,
        };
        let block = progress
            .filter(|_| !self.keyframes.borrow().is_empty())
            .and_then(|progress| self.sample_properties(cx, &target, Some(progress), order, false));
        target.set_animation_sample(
            cx.no_gc(),
            order,
            pseudo,
            self.animationeffect.is_css_transition(),
            block,
        );
    }

    pub(crate) fn commit_styles(&self, cx: &mut JSContext, order: u64) -> Fallible<()> {
        use crate::dom::node::Node;
        use crate::dom::types::{HTMLElement, SVGElement};
        let Some(target) = self.target_element.get() else {
            return Ok(());
        };
        if self.pseudo.borrow().is_some()
            || !(target.is::<HTMLElement>() || target.is::<SVGElement>())
        {
            return Err(Error::NoModificationAllowed(None));
        }
        let node = target.upcast::<Node>();
        if !node.is_connected()
            || target.style(cx).is_none()
            || !node.is_being_rendered_or_delegates_rendering(None)
        {
            return Err(Error::InvalidState(None));
        }

        let progress = self.animationeffect.commit_progress();
        if let Some(block) = self.sample_properties(cx, &target, progress, order, true) {
            crate::dom::cssstyledeclaration::CSSStyleOwner::commit_animation(cx, &target, &block);
        }
        Ok(())
    }

    fn sample_properties(
        &self,
        cx: &mut JSContext,
        target: &Element,
        progress: Option<f64>,
        order: u64,
        committing: bool,
    ) -> Option<PropertyDeclarationBlock> {
        use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
        use crate::dom::node::Node;
        use style::context::TreeCountingCaches;
        use style::dom::DummyElementContext;
        use style::properties::StyleBuilder;
        use style::properties::animated_properties::AnimationValue;
        use style::rule_cache::RuleCacheConditions;
        use style::stylesheets::container_rule::ContainerSizeQuery;
        use style::values::animated::{Animate, Procedure};
        use style::values::computed::Context;
        use style::values::generics::easing::BeforeFlag;

        let range = self.keyframe_range(cx);
        let needs_underlying = committing
            || self.Composite() != CompositeOperation::Replace
            || self.keyframes.borrow().iter().any(|frame| {
                matches!(
                    frame.composite,
                    CompositeOperationOrAuto::Add | CompositeOperationOrAuto::Accumulate
                )
            });
        let base = if needs_underlying {
            target.style(cx)?
        } else {
            target.style_without_reflow().or_else(|| target.style(cx))?
        };
        let parent = target
            .upcast::<Node>()
            .GetParentElement()
            .and_then(|parent| parent.style_without_reflow());
        let window = self.upcast::<AnimationEffect>().window();
        let mut layout = window.layout_mut();
        let stylist = layout.stylist_mut();
        let base = if needs_underlying {
            target.underlying_animation_style(stylist, &base, parent.as_deref(), order)
        } else {
            base
        };
        // Outside the active interval, the value to commit still includes lower
        // effects. The same underlying style supplies missing keyframe endpoints.
        let Some(progress) = progress else {
            let mut block = PropertyDeclarationBlock::new();
            for id in self.animated_properties(base.writing_mode) {
                if let Some(value) = AnimationValue::from_computed_values(id.as_borrowed(), &base) {
                    block.push(value.uncompute(), Importance::Normal);
                }
            }
            return (!block.is_empty()).then_some(block);
        };
        let device = stylist.device();
        let builder =
            StyleBuilder::for_derived_style(device, Some(stylist), &base, parent.as_deref());
        let mut conditions = RuleCacheConditions::default();
        let mut caches = TreeCountingCaches::default();
        let mut context = Context::new_for_animation(
            builder,
            false,
            stylist.quirks_mode(),
            &mut conditions,
            ContainerSizeQuery::none(),
            &DummyElementContext,
            &mut caches,
        );
        let frames = self.keyframes.borrow();
        let mut tracks: Vec<Vec<(usize, AnimationValue)>> = vec![];
        for (index, frame) in frames.iter().enumerate() {
            for property in &frame.declarations {
                for value in property.block.to_animation_value_iter(
                    &mut context,
                    &base,
                    device.default_computed_values(),
                ) {
                    let operation = match frame.composite {
                        CompositeOperationOrAuto::Auto => self.Composite(),
                        CompositeOperationOrAuto::Replace => CompositeOperation::Replace,
                        CompositeOperationOrAuto::Add => CompositeOperation::Add,
                        CompositeOperationOrAuto::Accumulate => CompositeOperation::Accumulate,
                    };
                    let value = if operation != CompositeOperation::Replace
                        && let Some(underlying) =
                            AnimationValue::from_computed_values(value.id(), &base)
                    {
                        let procedure = match operation {
                            CompositeOperation::Add => Procedure::Add,
                            CompositeOperation::Accumulate => Procedure::Accumulate { count: 1 },
                            CompositeOperation::Replace => unreachable!(),
                        };
                        underlying.animate(&value, procedure).unwrap_or(value)
                    } else {
                        value
                    };
                    if let Some(track) = tracks
                        .iter_mut()
                        .find(|track| track[0].1.id() == value.id())
                    {
                        track.push((index, value));
                    } else {
                        tracks.push(vec![(index, value)]);
                    }
                }
            }
        }
        // Release the stylist before asking layout for a transform reference box.
        drop(context);
        drop(layout);
        let mut result = PropertyDeclarationBlock::new();
        for track in tracks {
            let mut points: Vec<_> = track
                .into_iter()
                .filter_map(|(index, value)| {
                    Some((
                        *frames[index].resolved_offset(range.as_ref())?,
                        Some(index),
                        value,
                    ))
                })
                .collect();
            if points.is_empty() {
                continue;
            }
            if range.is_some() {
                points.sort_by(|a, b| a.0.total_cmp(&b.0));
            }
            if points[0].0 > 0. || points.last()?.0 < 1. {
                let Some(underlying) =
                    AnimationValue::from_computed_values(points[0].2.id(), &base)
                else {
                    continue;
                };
                if points[0].0 > 0. {
                    points.insert(0, (0., None, underlying.clone()));
                }
                if points.last()?.0 < 1. {
                    points.push((1., None, underlying));
                }
            }
            let right = points
                .partition_point(|point| point.0 <= progress)
                .clamp(1, points.len() - 1);
            let (start, index, from) = &points[right - 1];
            let (end, _, to) = &points[right];
            let mut distance = if end == start {
                if progress < *end { 0. } else { 1. }
            } else {
                (progress - start) / (end - start)
            };
            if let Some(index) = index {
                let easing = frames[*index].easing_function.str();
                let mut parser = Parser::new(&easing);
                if let Ok(function) = TimingFunction::parse(
                    &parser_context_for_document(
                        &window.Document(),
                        CssRuleType::Style,
                        ParsingMode::DEFAULT,
                        &window.Document().url().into_url().into(),
                    ),
                    &mut parser,
                ) {
                    distance = function
                        .to_computed_value_without_context()
                        .calculate_output(distance, BeforeFlag::Unset, 1e-7);
                }
            }
            let mut value = from
                .animate(to, Procedure::Interpolate { progress: distance })
                .unwrap_or_else(|()| {
                    if distance < 0.5 {
                        from.clone()
                    } else {
                        to.clone()
                    }
                });
            if let AnimationValue::Transform(transform) = &mut value {
                self.resolve_matrix_operations(target, transform);
            }
            let declaration = value.uncompute();
            let declaration = if committing {
                declaration.to_physical(base.writing_mode)
            } else {
                declaration
            };
            result.push(declaration, Importance::Normal);
        }
        (!result.is_empty()).then_some(result)
    }

    /// Stylo defers mismatched transforms that need percentage resolution.
    /// Resolve just the deferred suffix, preserving matching transform functions.
    fn resolve_matrix_operations(
        &self,
        target: &Element,
        transform: &mut style::values::computed::transform::Transform,
    ) {
        use crate::dom::node::{Node, NodeTraits};
        use layout_api::BoxAreaType;
        use style::values::animated::{Animate, Procedure};
        use style::values::computed::transform::{Matrix3D, TransformOperation};
        use style::values::generics::transform::TransformOperation::{
            AccumulateMatrix, InterpolateMatrix,
        };
        let mut reference = None;
        for operation in transform.0.iter_mut() {
            let (from_list, to_list, procedure) = match operation {
                InterpolateMatrix {
                    from_list,
                    to_list,
                    progress,
                } => (
                    from_list,
                    to_list,
                    Procedure::Interpolate {
                        progress: progress.0 as f64,
                    },
                ),
                AccumulateMatrix {
                    from_list,
                    to_list,
                    count,
                } => (
                    from_list,
                    to_list,
                    Procedure::Accumulate {
                        count: *count as u64,
                    },
                ),
                _ => continue,
            };
            let rect = reference.get_or_insert_with(|| {
                let window = target.owner_window();
                let node = target.upcast::<Node>();
                let rect = window.box_area_query_without_reflow(node, BoxAreaType::Border, true)?;
                Some(euclid::default::Rect::new(
                    euclid::default::Point2D::zero(),
                    euclid::default::Size2D::new(rect.size.width.into(), rect.size.height.into()),
                ))
            });
            let (Ok((from, from_3d)), Ok((to, to_3d))) = (
                from_list.to_transform_3d_matrix(rect.as_ref()),
                to_list.to_transform_3d_matrix(rect.as_ref()),
            ) else {
                continue;
            };
            let Ok(matrix) = Matrix3D::from(from).animate(&Matrix3D::from(to), procedure) else {
                continue;
            };
            *operation = if !from_3d
                && !to_3d
                && let Ok(planar) = matrix.into_2d()
            {
                TransformOperation::Matrix(planar)
            } else {
                TransformOperation::Matrix3D(matrix)
            };
        }
    }
}
