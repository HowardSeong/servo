/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use std::cell::Cell;
use std::default::Default;
use std::iter;

use dom_struct::dom_struct;
use embedder_traits::{EmbedderControlRequest, MouseButton, SelectElementRequest};
use embedder_traits::{SelectElementOption, SelectElementOptionOrOptgroup};
use html5ever::{local_name, LocalName, Prefix};
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use keyboard_types::{Key, KeyboardEvent, Modifiers, NamedKey};
use script_bindings::cell::{DomRefCell, Ref};
use script_bindings::dom::UnrootedDom;
use style::attr::AttrValue;
use stylo_dom::ElementState;

use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::HTMLCollectionBinding::HTMLCollectionMethods;
use crate::dom::bindings::codegen::Bindings::HTMLOptionElementBinding::HTMLOptionElementMethods;
use crate::dom::bindings::codegen::Bindings::HTMLOptionsCollectionBinding::HTMLOptionsCollectionMethods;
use crate::dom::bindings::codegen::Bindings::HTMLSelectElementBinding::HTMLSelectElementMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::GenericBindings::CharacterDataBinding::CharacterData_Binding::CharacterDataMethods;
use crate::dom::bindings::codegen::GenericBindings::HTMLOptGroupElementBinding::HTMLOptGroupElement_Binding::HTMLOptGroupElementMethods;
use crate::dom::bindings::codegen::Bindings::HTMLSlotElementBinding::HTMLSlotElement_Binding::HTMLSlotElementMethods;
use crate::dom::bindings::codegen::UnionTypes::ElementOrText;
use crate::dom::html::htmlslotelement::HTMLSlotElement;
use crate::dom::bindings::codegen::UnionTypes::{
    HTMLElementOrLong, HTMLOptionElementOrHTMLOptGroupElement,
};
use crate::dom::bindings::error::ErrorResult;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::characterdata::CharacterData;
use crate::dom::document::Document;
use crate::dom::document_embedder_controls::ControlElement;
use crate::dom::element::{AttributeMutation, Element};
use crate::dom::event::Event;
use crate::dom::event::{EventBubbles, EventCancelable, EventComposed};
use crate::dom::eventtarget::EventTarget;
use crate::dom::html::htmlcollection::{CollectionFilter, CollectionSource, HTMLCollection};
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::html::htmlformelement::{FormControl, FormDatum, FormDatumValue, HTMLFormElement};
use crate::dom::html::htmloptgroupelement::HTMLOptGroupElement;
use crate::dom::html::htmloptionelement::HTMLOptionElement;
use crate::dom::html::htmlhrelement::HTMLHRElement;
use crate::dom::html::htmloptionscollection::HTMLOptionsCollection;
use crate::dom::node::{BindContext, ChildrenMutation, Node, NodeTraits, UnbindContext};
use crate::dom::nodelist::NodeList;
use crate::dom::shadowroot::ShadowRoot;
use crate::dom::shadowroot::ua_shadowroot::{CreateUAShadowRootForSelf, UAShadowRoot};
use crate::dom::text::Text;
use crate::dom::types::{FocusEvent, HTMLDataListElement, MouseEvent};
use crate::dom::validation::{is_barred_by_datalist_ancestor, Validatable};
use crate::dom::validitystate::{ValidationFlags, ValidityState, ValidityStateData};
use crate::dom::node::virtualmethods::VirtualMethods;

const DEFAULT_SELECT_SIZE: u32 = 0;

const SELECT_BOX_STYLE: &str = "
    display: flex;
    align-items: center;
    gap: 4px;
    appearance: inherit;
";

const TEXT_CONTAINER_STYLE: &str = "
    flex: 1;
    min-width: 0;
    min-height: 1lh;
    overflow-x: clip;
    white-space: pre;
";

/// The labels of all options, one per line. They take no space in the block axis and are never
/// shown, but make the select as wide as its widest option, whichever one is selected.
const SIZER_STYLE: &str = "
    height: 0;
    overflow-y: clip;
    visibility: hidden;
";

const CHEVRON_CONTAINER_STYLE: &str = "
    background-image: url('data:image/svg+xml,<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"180\" height=\"180\" viewBox=\"0 0 180 180\"> <path d=\"M10 50h160L90 130z\" style=\"fill:currentcolor\"/> </svg>');
    background-size: 100%;
    background-repeat: no-repeat;
    background-position: center;

    vertical-align: middle;
    line-height: 1;
";

#[derive(JSTraceable, MallocSizeOf)]
struct OptionsFilter;
impl CollectionFilter for OptionsFilter {
    fn filter<'a>(&self, element: &'a Element, root: &'a Node) -> bool {
        let Some(option) = element.downcast::<HTMLOptionElement>() else {
            return false;
        };
        let Some(select) = option.cached_nearest_ancestor_select() else {
            return false;
        };
        root == select.upcast()
    }
}

/// Provides selected options directly via [`HTMLSelectElement::list_of_options`].
#[derive(JSTraceable, MallocSizeOf)]
struct SelectedOptionsSource;

impl CollectionSource for SelectedOptionsSource {
    fn iter<'b>(
        &'b self,
        no_gc: &'b NoGC,
        root: &'b Node,
    ) -> Box<dyn Iterator<Item = UnrootedDom<'b, Element>> + 'b> {
        let select = root
            .downcast::<HTMLSelectElement>()
            .expect("SelectedOptionsSource must be rooted on an HTMLSelectElement");
        Box::new(
            select
                .list_of_options(no_gc)
                .filter(|option| option.Selected())
                .map(UnrootedDom::upcast::<Element>),
        )
    }
}

#[dom_struct]
pub(crate) struct HTMLSelectElement {
    htmlelement: HTMLElement,
    options: MutNullableDom<HTMLOptionsCollection>,
    selected_options: MutNullableDom<HTMLCollection>,
    form_owner: MutNullableDom<HTMLFormElement>,
    labels_node_list: MutNullableDom<NodeList>,
    /// <https://html.spec.whatwg.org/multipage/#user-validity>
    user_validity: Cell<bool>,
    removing_all_options: Cell<bool>,
    validity_state: ValidityStateData,
    shadow_tree: DomRefCell<Option<ShadowTree>>,
    /// Whether the contents of the [`ShadowTree`] are outdated. They are only updated before
    /// layout, since otherwise adding many options would go through all of them each time.
    shadow_tree_is_stale: Cell<bool>,
    /// Whether the children of this element have to be assigned to [`ShadowTree::slot`] again.
    slot_is_stale: Cell<bool>,
}

/// Holds handles to all elements in the UA shadow tree
#[derive(Clone, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct ShadowTree {
    selected_option: Dom<Text>,
    sizer: Dom<Text>,
    select_box: Dom<Element>,
    list_box: Dom<Element>,
    slot: Dom<HTMLSlotElement>,
    rows: Cell<u32>,
}

impl UAShadowRoot<ShadowTree> for HTMLSelectElement {
    fn store_for_shadow_tree(&self, cx: &mut JSContext, shadow_root: DomRoot<ShadowRoot>) {
        let document = self.owner_document();

        let select_box = self.create_element_in_ua_shadowroot(cx, local_name!("div"));
        select_box.set_string_attribute(cx, &local_name!("style"), SELECT_BOX_STYLE.into());
        shadow_root
            .upcast::<Node>()
            .AppendChild(cx, select_box.upcast::<Node>())
            .unwrap();

        let text_container = self.create_element_in_ua_shadowroot(cx, local_name!("div"));
        text_container.set_string_attribute(cx, &local_name!("style"), TEXT_CONTAINER_STYLE.into());
        select_box
            .upcast::<Node>()
            .AppendChild(cx, text_container.upcast::<Node>())
            .unwrap();

        // This precedes the selected option, so that the last baseline is the one of that option.
        let sizer_container = self.create_element_in_ua_shadowroot(cx, local_name!("div"));
        sizer_container.set_string_attribute(cx, &local_name!("style"), SIZER_STYLE.into());
        let sizer = Text::new(cx, DOMString::new(), &document);
        sizer_container
            .upcast::<Node>()
            .AppendChild(cx, sizer.upcast::<Node>())
            .unwrap();
        text_container
            .upcast::<Node>()
            .AppendChild(cx, sizer_container.upcast::<Node>())
            .unwrap();

        let text = Text::new(cx, DOMString::new(), &document);
        text_container
            .upcast::<Node>()
            .AppendChild(cx, text.upcast::<Node>())
            .unwrap();

        let chevron_container =
            self.create_element_in_ua_shadowroot(cx, LocalName::from("rook-select-chevron"));
        // The user agent stylesheet sets the size, and hides it when `appearance` is `none`.
        chevron_container.set_string_attribute(
            cx,
            &local_name!("style"),
            CHEVRON_CONTAINER_STYLE.into(),
        );
        select_box
            .upcast::<Node>()
            .AppendChild(cx, chevron_container.upcast::<Node>())
            .unwrap();

        // Keep a stable slot as the inheritance parent of the options, even
        // when their list is hidden behind a collapsed select.
        let list_box = self.create_element_in_ua_shadowroot(cx, local_name!("div"));
        let slot = self.create_element_in_ua_shadowroot(cx, local_name!("slot"));
        let slot = DomRoot::downcast::<HTMLSlotElement>(slot).unwrap();
        slot.upcast::<Element>().set_string_attribute(cx, &local_name!("style"), "display: contents".into());
        list_box.upcast::<Node>().AppendChild(cx, slot.upcast()).unwrap();
        shadow_root.upcast::<Node>().AppendChild(cx, list_box.upcast()).unwrap();

        let _ = self
            .shadow_tree
            .safe_borrow_mut(cx.no_gc())
            .insert(ShadowTree {
                selected_option: text.as_traced(),
                sizer: sizer.as_traced(),
                select_box: select_box.as_traced(),
                list_box: list_box.as_traced(),
                slot: slot.as_traced(),
                rows: Cell::new(0),
            });
    }

    fn borrow_for_shadow_tree(&self) -> Ref<'_, Option<ShadowTree>> {
        self.shadow_tree.borrow()
    }
}

impl HTMLSelectElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> HTMLSelectElement {
        HTMLSelectElement {
            htmlelement: HTMLElement::new_inherited_with_state(
                ElementState::ENABLED | ElementState::VALID | ElementState::OPTIONAL_,
                local_name,
                prefix,
                document,
            ),
            options: Default::default(),
            selected_options: Default::default(),
            form_owner: Default::default(),
            labels_node_list: Default::default(),
            user_validity: Cell::new(false),
            removing_all_options: Cell::new(false),
            shadow_tree_is_stale: Cell::new(true),
            slot_is_stale: Cell::new(true),
            validity_state: Default::default(),
            shadow_tree: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<HTMLSelectElement> {
        let n = Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(HTMLSelectElement::new_inherited(
                local_name, prefix, document,
            )),
            document,
            proto,
        );

        n.upcast::<Node>().set_weird_parser_insertion_mode();
        n
    }

    /// <https://html.spec.whatwg.org/multipage/#concept-select-option-list>
    pub(crate) fn list_of_options<'b>(
        &self,
        no_gc: &'b NoGC,
    ) -> impl Iterator<Item = UnrootedDom<'b, HTMLOptionElement>> + use<'b> {
        let self_node = self.upcast::<Node>();

        // Step 1. Let options be « ».
        let mut iterator = self_node.traverse_preorder_unrooted(no_gc, ShadowIncluding::No);

        // Step 2. Let node be the first child of select in tree order.
        iterator.next();

        // Step 3. While node is not null:
        iter::from_fn(move || {
            loop {
                let node = iterator.peek()?.clone();

                // Step 3.2. If any of the following conditions are true:
                //   - node is a select element;
                //   - node is an hr element;
                //   - node is an option element;
                //   - node is a datalist element;
                //   - node is an optgroup element and node has an ancestor optgroup in between itself
                //     and select,
                // then set node to the next descendant of select in tree order, excluding node's
                // descendants, if any such node exists; otherwise null.
                if skip_descendants_for_list_of_options(no_gc, &node) {
                    iterator.next_skipping_children();
                } else {
                    // Step 3.3. Otherwise, set node to the next descendant of select in tree order, if any
                    // such node exists; otherwise null.
                    iterator.next();
                }

                // Step 3.1. If node is an option element, then append node to options.
                if let Some(option) = UnrootedDom::downcast::<HTMLOptionElement>(node) {
                    return Some(option);
                }
            }
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#placeholder-label-option>
    /// > If a select element has a required attribute specified, and has a display size of 1; and
    /// > if the value of the first option element in the select element's list of options (if any) is
    /// > the empty string, and that option element does not have an ancestor optgroup in between
    /// > itself and the select element, then that option is the select element's placeholder label
    /// > option.
    /// >
    /// > If a select element has a required attribute specified, does not have a multiple attribute
    /// > specified, and has a display size of 1, then the select element must have a placeholder label
    /// > option.
    fn get_placeholder_label_option(&self, no_gc: &NoGC) -> Option<DomRoot<HTMLOptionElement>> {
        if self.Required() && !self.Multiple() && self.display_size() == 1 {
            self.list_of_options(no_gc)
                .next()
                .filter(|node| {
                    node.Value().is_empty() &&
                        !has_ancestor_optgroup_between_self_and_select(no_gc, node.upcast())
                })
                .map(|node| node.as_rooted())
        } else {
            None
        }
    }

    fn update_related_validity_states(&self, cx: &mut JSContext) {
        self.perform_validation_and_update(cx, ValidationFlags::VALUE_MISSING);
        self.update_user_valid_state(cx.no_gc());
    }

    pub(crate) fn set_user_validity(&self, no_gc: &NoGC, value: bool) {
        if self.user_validity.get() != value {
            self.user_validity.set(value);
            self.update_user_valid_state(no_gc);
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#selector-user-valid>
    /// <https://html.spec.whatwg.org/multipage/#selector-user-invalid>
    pub(crate) fn update_user_valid_state(&self, no_gc: &NoGC) {
        if self.user_validity.get() {
            let satisfies_constraints =
                self.is_instance_validatable(no_gc) && self.satisfies_constraints();
            let element = self.upcast::<Element>();
            element.set_state(no_gc, ElementState::USER_VALID, satisfies_constraints);
            element.set_state(no_gc, ElementState::USER_INVALID, !satisfies_constraints);
        } else {
            // Avoid computing constraint validation if user validity is false
            let element = self.upcast::<Element>();
            element.set_state(no_gc, ElementState::USER_VALID, false);
            element.set_state(no_gc, ElementState::USER_INVALID, false);
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#the-select-element:concept-form-reset-control>
    pub(crate) fn reset(&self, cx: &mut JSContext) {
        // Step 1. Set selectElement's user validity to false.
        self.set_user_validity(cx.no_gc(), false);
        // Step 2. For each optionElement of selectElement's list of options:
        for opt in self.list_of_options(cx) {
            // Step 2.1. If optionElement has a selected attribute, then set
            // optionElement's selectedness to true; otherwise set it to false.
            opt.set_selectedness(cx, opt.DefaultSelected());
            // Step 2.2. Set optionElement's dirtiness to false.
            opt.set_dirtiness(false);
        }
        // Step 3. Run the selectedness setting algorithm given selectElement.
        self.selectedness_setting_algorithm(cx);
        self.update_related_validity_states(cx);
        self.mark_shadow_tree_as_stale();
        // Step 4. Update a select's descendant selectedcontent elements
        // given selectElement.
        self.update_a_selects_descendant_selectedcontent_elements(cx);
    }

    pub(crate) fn set_removing_all_options(&self, removing: bool) {
        self.removing_all_options.set(removing);
    }

    /// <https://html.spec.whatwg.org/multipage/#selectedness-setting-algorithm>
    pub(crate) fn selectedness_setting_algorithm(&self, no_gc: &NoGC) -> bool {
        // Step 1. If select has the multiple attribute, then return false.
        if self.Multiple() || self.removing_all_options.get() {
            return false;
        }

        // Step 2. Let hasChanged be false.
        let mut has_changed = false;
        // Step 3. Let firstEnabledOption be null.
        let mut first_enabled: Option<DomRoot<HTMLOptionElement>> = None;
        // Step 4. Let lastSelectedOption be null.
        let mut last_selected: Option<DomRoot<HTMLOptionElement>> = None;

        // Step 5. For each option of select's list of options:
        for option in self.list_of_options(no_gc) {
            // Step 5.1. If option's selectedness is true:
            if option.Selected() {
                // Step 5.1.1. If lastSelectedOption is not null:
                if let Some(last_selected) = &last_selected {
                    // Step 5.1.1.1. Set lastSelectedOption's selectedness to false.
                    last_selected.set_selectedness(no_gc, false);
                    // Step 5.1.1.2. Set hasChanged to true.
                    has_changed = true;
                }
                // Step 5.1.2. Set lastSelectedOption to option.
                last_selected = Some(option.as_rooted());
            }
            // Step 5.2 If firstEnabledOption is null and option is not disabled, then set
            // firstEnabledOption to option.
            if first_enabled.is_none() && !option.is_option_disabled(no_gc) {
                first_enabled = Some(option.as_rooted());
            }
        }

        // Step 6. If lastSelectedOption is null, firstEnabledOption is not null, and select's
        // display size is 1:
        if last_selected.is_none() &&
            let Some(first_enabled) = first_enabled &&
            self.display_size() == 1
        {
            // Step 6.1. Set firstEnabledOption's selectedness to true.
            first_enabled.set_selectedness(no_gc, true);
            // Step 6.2 Set hasChanged to true.
            has_changed = true;
        }

        // Step 7. Return hasChanged.
        has_changed
    }

    /// <https://html.spec.whatwg.org/multipage/#constructing-the-form-data-set>
    /// Step 5.6 (specific to HTMLSelectElement)
    pub(crate) fn push_form_data(&self, no_gc: &NoGC, data_set: &mut Vec<FormDatum>) {
        if self.Name().is_empty() {
            return;
        }
        // 5.6. If the field element is a select element, then for each option element in the select
        // element's list of options whose selectedness is true and that is not disabled, create an
        // entry with name and the value of the option element, and append it to entry list.
        for opt in self.list_of_options(no_gc) {
            if opt.Selected() && !opt.is_option_disabled(no_gc) {
                data_set.push(FormDatum {
                    ty: self.Type(),
                    name: self.Name(),
                    value: FormDatumValue::String(opt.Value()),
                });
            }
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#concept-select-pick>
    pub(crate) fn pick_option(&self, no_gc: &NoGC, picked: &HTMLOptionElement) {
        if !self.Multiple() {
            let picked = picked.upcast();
            for opt in self.list_of_options(no_gc) {
                if opt.upcast::<HTMLElement>() != picked {
                    opt.set_selectedness(no_gc, false);
                }
            }
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#concept-select-size>
    fn display_size(&self) -> u32 {
        if self.Size() == 0 {
            if self.Multiple() { 4 } else { 1 }
        } else {
            self.Size()
        }
    }

    pub(crate) fn mark_shadow_tree_as_stale(&self) {
        if !self.shadow_tree_is_stale.replace(true) && self.upcast::<Node>().is_connected() {
            self.owner_document()
                .add_select_with_stale_shadow_tree(self);
        }
    }

    /// Called before layout.
    pub(crate) fn update_shadow_tree(&self, cx: &mut JSContext) {
        if !self.shadow_tree_is_stale.replace(false) {
            return;
        }
        let shadow_tree = self.shadow_tree(cx);
        if self.slot_is_stale.replace(false) {
            let items = self
                .upcast::<Node>()
                .children()
                .filter_map(DomRoot::downcast::<Element>)
                .map(ElementOrText::Element)
                .collect();
            shadow_tree.slot.Assign(cx, items);
        }
        let rows = self.display_size();
        if shadow_tree.rows.replace(rows) != rows {
            let (summary, list) = if rows > 1 {
                ("display:none", format!("overflow:auto; height:{}lh; max-height:100%", rows))
            } else {
                (SELECT_BOX_STYLE, "display:none".to_string())
            };
            shadow_tree.select_box.set_string_attribute(cx, &local_name!("style"), summary.into());
            shadow_tree.list_box.set_string_attribute(cx, &local_name!("style"), list.into());
        }

        let selected_options = self.selected_options(cx.no_gc());
        let selected_options_count = selected_options.len();

        let displayed_text = if selected_options_count == 0 {
            String::new()
        } else if selected_options_count == 1 {
            let first_selected_option = self
                .selected_option(cx.no_gc())
                .or_else(|| self.list_of_options(cx.no_gc()).next());

            let first_selected_option_text = first_selected_option
                .map(|option| option.displayed_label())
                .unwrap_or_default();

            // Replace newlines with whitespace, then collapse and trim whitespace
            itertools::join(first_selected_option_text.str().split_whitespace(), " ")
        } else {
            format!("{selected_options_count} selected")
        };

        shadow_tree
            .selected_option
            .upcast::<CharacterData>()
            .SetData(cx, displayed_text.trim().into());

        // Collect the labels that determine the width of this select.
        let labels = if self.display_size() > 1 {
            String::new()
        } else {
            itertools::join(
                self.list_of_options(cx.no_gc()).map(|option| {
                    itertools::join(option.displayed_label().str().split_whitespace(), " ")
                }),
                "\n",
            )
        };
        let sizer = shadow_tree.sizer.upcast::<CharacterData>();
        if *sizer.data() != *labels {
            sizer.SetData(cx, labels.into());
        }
    }

    pub(crate) fn selected_option<'b>(
        &self,
        no_gc: &'b NoGC,
    ) -> Option<UnrootedDom<'b, HTMLOptionElement>> {
        self.list_of_options(no_gc)
            .find(|opt_elem| opt_elem.Selected())
            .or_else(|| self.list_of_options(no_gc).next())
    }

    pub(crate) fn selected_options<'b>(
        &self,
        no_gc: &'b NoGC,
    ) -> Vec<UnrootedDom<'b, HTMLOptionElement>> {
        self.list_of_options(no_gc)
            .filter(|opt_elem| opt_elem.Selected())
            .collect()
    }

    fn option_is_hidden(option: &HTMLOptionElement) -> bool {
        option.upcast::<Element>().has_attribute(&local_name!("hidden")) ||
            option.upcast::<Node>().ancestors()
                .take_while(|node| !node.is::<HTMLSelectElement>())
                .any(|node| node.downcast::<Element>().is_some_and(|element| {
                    element.has_attribute(&local_name!("hidden"))
                }))
    }

    pub(crate) fn handle_select_key(&self, cx: &mut JSContext, event: &KeyboardEvent) -> bool {
        if !self.may_have_embedder_control() || event.is_composing {
            return false;
        }
        if self.display_size() == 1 && ((event.modifiers.is_empty() && matches!(&event.key, Key::Character(c) if c == " ")) ||
            (event.modifiers == Modifiers::ALT &&
                matches!(event.key, Key::Named(NamedKey::ArrowDown | NamedKey::ArrowUp))))
        {
            if !event.repeat {
                self.show_menu(cx);
            }
            return true;
        }
        if !event.modifiers.is_empty() || (self.Multiple() && self.display_size() == 1) {
            return false;
        }
        let Key::Named(key) = event.key else {
            return false;
        };
        let forward = match key {
            NamedKey::ArrowDown | NamedKey::ArrowRight | NamedKey::Home => true,
            NamedKey::ArrowUp | NamedKey::ArrowLeft | NamedKey::End => false,
            _ => return false,
        };
        let selected = usize::try_from(self.SelectedIndex(cx)).ok();
        let mut next = None;
        for (index, option) in self.list_of_options(cx.no_gc()).enumerate() {
            if !matches!(key, NamedKey::Home | NamedKey::End) &&
                let Some(selected) = selected &&
                if forward { index <= selected } else { index >= selected }
            {
                continue;
            }
            if option.is_option_disabled(cx.no_gc()) || Self::option_is_hidden(&option) {
                continue;
            }
            next = Some(index);
            if forward {
                break;
            }
        }
        if next != selected && let Some(index) = next {
            self.handle_embedder_response(cx, vec![index]);
        }
        true
    }

    pub(crate) fn activate_list_item(&self, cx: &mut JSContext, option: &HTMLOptionElement, extend: bool) {
        if self.display_size() <= 1 || self.is_form_element_disabled() ||
            option.is_option_disabled(cx.no_gc()) {
            return;
        }
        let mut selection = Vec::new();
        for (index, item) in self.list_of_options(cx.no_gc()).enumerate() {
            let selected = if self.Multiple() && extend {
                item.Selected() != (*item == option)
            } else {
                *item == option
            };
            if selected {
                selection.push(index);
            }
        }
        self.handle_embedder_response(cx, selection);
    }

    pub(crate) fn show_menu(&self, cx: &mut JSContext) {
        // Use the same option list for picker ids and responses, including
        // options inside wrappers. Hidden entries still occupy a DOM index.
        let mut options = Vec::new();
        let mut selected_options = Vec::new();
        let mut previous_group = None;
        for (id, option) in self.list_of_options(cx.no_gc()).enumerate() {
            if option.Selected() {
                selected_options.push(id);
            }
            if Self::option_is_hidden(&option) {
                continue;
            }
            let row = SelectElementOption {
                id,
                label: option.displayed_label().into(),
                is_disabled: option.is_option_disabled(cx.no_gc()),
            };
            let group = option.upcast::<Node>().ancestors()
                .take_while(|node| !node.is::<HTMLSelectElement>())
                .find_map(DomRoot::downcast::<HTMLOptGroupElement>);
            if let Some(group) = group {
                if previous_group.as_ref() == Some(&group) &&
                    let Some(SelectElementOptionOrOptgroup::Optgroup { options, .. }) = options.last_mut()
                {
                    options.push(row);
                } else {
                    options.push(SelectElementOptionOrOptgroup::Optgroup {
                        label: group.Label().into(),
                        options: vec![row],
                    });
                }
                previous_group = Some(group);
            } else {
                previous_group = None;
                options.push(row.into());
            }
        }
        if options.is_empty() {
            return;
        }

        self.owner_document()
            .embedder_controls()
            .show_embedder_control(
                cx,
                ControlElement::Select(Dom::from_ref(self)),
                EmbedderControlRequest::SelectElement(SelectElementRequest {
                    options,
                    selected_options,
                    allow_select_multiple: self.Multiple(),
                }),
                None,
            );
        self.upcast::<Element>().set_open_state(cx.no_gc(), true);
    }

    pub(crate) fn handle_embedder_response(&self, cx: &mut JSContext, selected_values: Vec<usize>) {
        self.upcast::<Element>().set_open_state(cx.no_gc(), false);

        let selected_values = if self.Multiple() {
            selected_values
        } else {
            selected_values.into_iter().take(1).collect()
        };

        let mut selection_did_change = false;
        for (index, option) in self.list_of_options(cx.no_gc()).enumerate() {
            let should_be_selected = selected_values.contains(&index);
            let option_selected_did_change = option.Selected() != should_be_selected;

            if option_selected_did_change {
                selection_did_change = true;
            }

            option.set_selectedness(cx.no_gc(), should_be_selected);

            if option_selected_did_change {
                option.set_dirtiness(true);
            }
        }

        if selection_did_change {
            self.update_related_validity_states(cx);
            self.mark_shadow_tree_as_stale();
            self.send_update_notifications();
        }
    }

    /// A size or disabledness change can select the first enabled option.
    /// Even without a selection change the placeholder rules may have changed.
    pub(crate) fn refresh_selection(&self, cx: &mut JSContext) {
        self.selectedness_setting_algorithm(cx.no_gc());
        self.update_related_validity_states(cx);
        self.mark_shadow_tree_as_stale();
        self.update_a_selects_descendant_selectedcontent_elements(cx);
    }

    /// <https://html.spec.whatwg.org/multipage/#send-select-update-notifications>
    fn send_update_notifications(&self) {
        // > When the user agent is to send select update notifications, queue an element task on the
        // > user interaction task source given the select element to run these steps:
        let this = Trusted::new(self);
        self.owner_global()
            .task_manager()
            .user_interaction_task_source()
            .queue(task!(send_select_update_notification: move |cx| {
                let this = this.root();

                // Step 1. Set the select element's user validity to true.
                this.set_user_validity(cx.no_gc(), true);

                // Step 2. Fire an event named input at the select element, with the bubbles and composed
                // attributes initialized to true.
                this.upcast::<EventTarget>()
                    .fire_event_with_params(
                        cx,
                        atom!("input"),
                        EventBubbles::Bubbles,
                        EventCancelable::NotCancelable,
                        EventComposed::Composed,
                    );

                // Step 3. Fire an event named change at the select element, with the bubbles attribute initialized
                // to true.
                this.upcast::<EventTarget>()
                    .fire_bubbling_event(cx, atom!("change"));
            }));
    }

    fn may_have_embedder_control(&self) -> bool {
        !self.is_form_element_disabled()
    }

    /// <https://html.spec.whatwg.org/multipage/#select-enabled-selectedcontent>
    pub(crate) fn get_enabled_selectedcontent(&self) -> Option<DomRoot<Element>> {
        // Step 1. If select has the multiple attribute, then return null.
        if self.Multiple() {
            return None;
        }

        // Step 2. Let selectedcontent be the first selectedcontent element descendant
        // of select in tree order if any such element exists; otherwise return null.
        // TODO: Step 3. If selectedcontent's disabled is true, then return null.
        // NOTE: We don't actually implement selectedcontent yet
        // Step 4. Return selectedcontent.
        self.upcast::<Node>()
            .traverse_preorder(ShadowIncluding::No)
            .skip(1)
            .filter_map(DomRoot::downcast::<Element>)
            .find(|element| element.local_name() == &local_name!("selectedcontent"))
    }

    /// <https://html.spec.whatwg.org/multipage/#update-a-select's-descendant-selectedcontent-elements>
    pub(crate) fn update_a_selects_descendant_selectedcontent_elements(&self, cx: &mut JSContext) {
        // Step 1. If select has the multiple attribute, then return.
        if self.Multiple() {
            return;
        }

        // Step 2. Let descendantSelectedcontents be a list of select's descendants, in tree order,
        // that are selectedcontent elements whose disabled is false.
        let descendant_selected_contents = self.get_enabled_selectedcontent();

        // Step 3. For each selectedcontent of descendantSelectedcontents: update a selectedcontent
        // given select and selectedcontent.
        //
        // Note: This is a bit different than the specification, because we do not yet support
        // `selectedcontent`.
        if let Some(selected_content) = descendant_selected_contents {
            self.update_a_selected_content(cx, &selected_content);
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#update-a-selectedcontent>
    fn update_a_selected_content(&self, cx: &mut JSContext, selected_content: &Element) {
        // Step 1. If selectedcontent's disabled is true, then return.
        // TODO: We do not yet calculate the selectedcontent's disabledness and it is
        // different than the form control disabled state.

        // Step 2. Let option be the first option in select's list of options whose selectedness is
        // true, if any such option exists; otherwise null.
        let option = self
            .list_of_options(cx.no_gc())
            .find(|option| option.Selected())
            .map(|option| option.as_rooted());

        match option {
            None => {
                // Step 3. If option is null, then clear a selectedcontent given selectedcontent.
                // This is <https://html.spec.whatwg.org/multipage/#clear-a-selectedcontent>
                // Step 1. Replace all with null within selectedcontent.
                Node::replace_all(cx, None, selected_content.upcast());
            },
            Some(option) => {
                // Step 4. Otherwise, clone an option into a selectedcontent given option and
                // selectedcontent.
                option.clone_an_option_into_selectedcontent(cx, selected_content);
            },
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#concept-fe-disabled>
    /// <https://html.spec.whatwg.org/multipage/#concept-element-disabled>
    pub(crate) fn is_form_element_disabled(&self) -> bool {
        // For select elements, the form element disabled concept is aligned with the disabled state.
        self.upcast::<Element>()
            .state()
            .contains(ElementState::DISABLED)
    }
}

impl HTMLSelectElementMethods<crate::DomTypeHolder> for HTMLSelectElement {
    /// <https://html.spec.whatwg.org/multipage/#dom-select-add>
    fn Add(
        &self,
        cx: &mut JSContext,
        element: HTMLOptionElementOrHTMLOptGroupElement,
        before: Option<HTMLElementOrLong>,
    ) -> ErrorResult {
        self.Options(cx).Add(cx, element, before)
    }

    // https://html.spec.whatwg.org/multipage/#dom-fe-disabled
    make_bool_getter!(Disabled, "disabled");

    // https://html.spec.whatwg.org/multipage/#dom-fe-disabled
    make_bool_setter!(SetDisabled, "disabled");

    /// <https://html.spec.whatwg.org/multipage/#dom-fae-form>
    fn GetForm(&self) -> Option<DomRoot<HTMLFormElement>> {
        self.form_owner()
    }

    // https://html.spec.whatwg.org/multipage/#dom-select-multiple
    make_bool_getter!(Multiple, "multiple");

    // https://html.spec.whatwg.org/multipage/#dom-select-multiple
    make_bool_setter!(SetMultiple, "multiple");

    /// <https://html.spec.whatwg.org/multipage/#dom-fe-autocomplete>
    fn Autocomplete(&self) -> DOMString {
        self.autocomplete_idl_value()
    }

    make_setter!(SetAutocomplete, "autocomplete");

    // https://html.spec.whatwg.org/multipage/#dom-fe-name
    make_getter!(Name, "name");

    // https://html.spec.whatwg.org/multipage/#dom-fe-name
    make_atomic_setter!(SetName, "name");

    // https://html.spec.whatwg.org/multipage/#dom-select-required
    make_bool_getter!(Required, "required");

    // https://html.spec.whatwg.org/multipage/#dom-select-required
    make_bool_setter!(SetRequired, "required");

    // https://html.spec.whatwg.org/multipage/#dom-select-size
    make_uint_getter!(Size, "size", DEFAULT_SELECT_SIZE);

    // https://html.spec.whatwg.org/multipage/#dom-select-size
    make_uint_setter!(SetSize, "size", DEFAULT_SELECT_SIZE);

    /// <https://html.spec.whatwg.org/multipage/#dom-select-type>
    fn Type(&self) -> DOMString {
        DOMString::from(if self.Multiple() {
            "select-multiple"
        } else {
            "select-one"
        })
    }

    // https://html.spec.whatwg.org/multipage/#dom-lfe-labels
    make_labels_getter!(Labels, labels_node_list);

    /// <https://html.spec.whatwg.org/multipage/#dom-select-options>
    fn Options(&self, cx: &mut JSContext) -> DomRoot<HTMLOptionsCollection> {
        self.options.or_init(|| {
            let window = self.owner_window();
            HTMLOptionsCollection::new(cx, &window, self, Box::new(OptionsFilter))
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-select-selectedoptions>
    fn SelectedOptions(&self, cx: &mut JSContext) -> DomRoot<HTMLCollection> {
        self.selected_options.or_init(|| {
            let window = self.owner_window();
            HTMLCollection::new_with_source(
                cx,
                &window,
                self.upcast(),
                Box::new(SelectedOptionsSource),
            )
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-select-length>
    fn Length(&self, cx: &mut JSContext) -> u32 {
        self.Options(cx).Length(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-select-length>
    fn SetLength(&self, cx: &mut JSContext, length: u32) {
        self.Options(cx).SetLength(cx, length)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-select-item>
    fn Item(&self, cx: &mut JSContext, index: u32) -> Option<DomRoot<Element>> {
        self.Options(cx).upcast().Item(cx, index)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-select-item>
    fn IndexedGetter(&self, cx: &mut JSContext, index: u32) -> Option<DomRoot<Element>> {
        self.Options(cx).IndexedGetter(cx, index)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-select-setter>
    fn IndexedSetter(
        &self,
        cx: &mut JSContext,
        index: u32,
        value: Option<&HTMLOptionElement>,
    ) -> ErrorResult {
        self.Options(cx).IndexedSetter(cx, index, value)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-select-nameditem>
    fn NamedItem(&self, cx: &mut JSContext, name: DOMString) -> Option<DomRoot<HTMLOptionElement>> {
        self.Options(cx)
            .NamedGetter(cx, name)
            .and_then(DomRoot::downcast::<HTMLOptionElement>)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-select-remove>
    fn Remove_(&self, cx: &mut JSContext, index: i32) {
        self.Options(cx).Remove(cx, index)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-select-remove>
    fn Remove(&self, cx: &mut JSContext) {
        self.upcast::<Element>().Remove(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-select-value>
    fn Value(&self, cx: &JSContext) -> DOMString {
        self.list_of_options(cx.no_gc())
            .find(|opt_elem| opt_elem.Selected())
            .map(|opt_elem| opt_elem.Value())
            .unwrap_or_default()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-select-value>
    fn SetValue(&self, cx: &mut JSContext, value: DOMString) {
        let mut opt_iter = self.list_of_options(cx.no_gc());
        // Reset until we find an <option> with a matching value
        for opt in opt_iter.by_ref() {
            if opt.Value() == value {
                opt.set_selectedness(cx.no_gc(), true);
                opt.set_dirtiness(true);
                break;
            }
            opt.set_selectedness(cx.no_gc(), false);
        }
        // Reset remaining <option> elements
        for opt in opt_iter {
            opt.set_selectedness(cx.no_gc(), false);
        }

        self.update_related_validity_states(cx);
        self.mark_shadow_tree_as_stale();
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-select-selectedindex>
    fn SelectedIndex(&self, cx: &JSContext) -> i32 {
        self.list_of_options(cx.no_gc())
            .enumerate()
            .filter(|(_, opt_elem)| opt_elem.Selected())
            .map(|(i, _)| i as i32)
            .next()
            .unwrap_or(-1)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-select-selectedindex>
    fn SetSelectedIndex(&self, cx: &mut JSContext, index: i32) {
        let mut selection_did_change = false;

        {
            let mut opt_iter = self.list_of_options(cx.no_gc());
            for opt in opt_iter.by_ref().take(index as usize) {
                selection_did_change |= opt.Selected();
                opt.set_selectedness(cx.no_gc(), false);
            }
            if let Some(selected_option) = opt_iter.next() {
                selection_did_change |= !selected_option.Selected();
                selected_option.set_selectedness(cx.no_gc(), true);
                selected_option.set_dirtiness(true);

                // Reset remaining <option> elements
                for opt in opt_iter {
                    selection_did_change |= opt.Selected();
                    opt.set_selectedness(cx.no_gc(), false);
                }
            }
        }

        if selection_did_change {
            self.update_related_validity_states(cx);
            self.mark_shadow_tree_as_stale();
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-willvalidate>
    fn WillValidate(&self, no_gc: &NoGC) -> bool {
        self.is_instance_validatable(no_gc)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-validity>
    fn Validity(&self, cx: &mut JSContext) -> DomRoot<ValidityState> {
        self.validity_state(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-checkvalidity>
    fn CheckValidity(&self, cx: &mut JSContext) -> bool {
        self.check_validity(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-reportvalidity>
    fn ReportValidity(&self, cx: &mut JSContext) -> bool {
        self.report_validity(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-validationmessage>
    fn ValidationMessage(&self, cx: &mut JSContext) -> DOMString {
        self.validation_message(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-setcustomvalidity>
    fn SetCustomValidity(&self, cx: &mut JSContext, error: DOMString) {
        self.set_custom_error_message(cx, error);
    }
}

impl VirtualMethods for HTMLSelectElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<HTMLElement>() as &dyn VirtualMethods)
    }

    fn attribute_mutated(
        &self,
        cx: &mut js::context::JSContext,
        attr: AttrRef<'_>,
        mutation: AttributeMutation,
    ) {
        let could_have_had_embedder_control = self.may_have_embedder_control();
        self.super_type()
            .unwrap()
            .attribute_mutated(cx, attr, mutation);
        match *attr.local_name() {
            local_name!("multiple") | local_name!("size") => {
                // Collapsing a multi-select retains the first selected option.
                if *attr.local_name() == local_name!("multiple") && mutation.is_removal() &&
                    let Some(first) = self.list_of_options(cx.no_gc()).find(|option| option.Selected())
                {
                    self.pick_option(cx.no_gc(), &first);
                }
                self.refresh_selection(cx);
            },
            local_name!("required") => {
                self.update_related_validity_states(cx);

                // https://html.spec.whatwg.org/multipage/#selector-required
                // > The :required pseudo-class must match any element falling into one of the following categories:
                // > - select elements that have a required attribute
                let element = self.upcast::<Element>();
                let required = matches!(mutation, AttributeMutation::Set(_));
                element.set_state(cx.no_gc(), ElementState::REQUIRED, required);

                // https://html.spec.whatwg.org/multipage/#selector-optional
                // > The :optional pseudo-class must match any element falling into one of the following categories:
                // > - select elements that do not have a required attribute
                element.set_state(cx.no_gc(), ElementState::OPTIONAL_, !required);
            },
            local_name!("form") => {
                self.form_attribute_mutated(cx, mutation);
            },
            local_name!("disabled") => {
                // Only invalidate when the disabled attribute got added or removed, changing the
                // value does not affect the disabledness.
                if !matches!(mutation, AttributeMutation::Set(Some(_))) {
                    // Invalidate optgroup and option elements whose nearest ancestor select
                    // disabledness might have changed
                    self.upcast::<Element>()
                        .invalidate_descendants_disabled_state(cx);
                    self.update_related_validity_states(cx);
                }
            },
            _ => {},
        }
        if could_have_had_embedder_control && !self.may_have_embedder_control() {
            self.owner_document()
                .embedder_controls()
                .hide_embedder_control_for_element(self.upcast());
        }
    }

    fn bind_to_tree(&self, cx: &mut JSContext, context: &BindContext) {
        if let Some(super_type) = self.super_type() {
            super_type.bind_to_tree(cx, context);
        }
        // The document may not know about it yet, or it may be another document now.
        if self.shadow_tree_is_stale.replace(false) {
            self.mark_shadow_tree_as_stale();
        }
    }

    fn unbind_from_tree(&self, cx: &mut JSContext, context: &UnbindContext) {
        self.super_type().unwrap().unbind_from_tree(cx, context);
        self.owner_document_unrooted(cx.no_gc())
            .embedder_controls()
            .hide_embedder_control_for_element(self.upcast());
    }

    fn children_changed(&self, cx: &mut JSContext, mutation: &ChildrenMutation) {
        if let Some(s) = self.super_type() {
            s.children_changed(cx, mutation);
        }

        self.slot_is_stale.set(true);
        self.mark_shadow_tree_as_stale();
    }

    fn parse_plain_attribute(&self, local_name: &LocalName, value: DOMString) -> AttrValue {
        match *local_name {
            local_name!("size") => AttrValue::from_u32(value.into(), DEFAULT_SELECT_SIZE),
            _ => self
                .super_type()
                .unwrap()
                .parse_plain_attribute(local_name, value),
        }
    }

    fn handle_event(&self, cx: &mut js::context::JSContext, event: &Event) {
        self.super_type().unwrap().handle_event(cx, event);
        if let Some(event) = event.downcast::<FocusEvent>() &&
            *event.upcast::<Event>().type_() == *"blur"
        {
            self.owner_document()
                .embedder_controls()
                .hide_embedder_control_for_element(self.upcast());
        }

        // https://html.spec.whatwg.org/multipage/#select-open-picker
        if self.display_size() == 1 && event.IsTrusted() &&
            !self
                .upcast::<HTMLElement>()
                .is_form_element_disabled(cx.no_gc()) &&
            let Some(mouse_event) = event.downcast::<MouseEvent>() &&
            mouse_event.button() == MouseButton::Primary &&
            *event.type_() == *"mousedown"
        {
            self.show_menu(cx);
        }
    }
}

impl FormControl for HTMLSelectElement {
    fn form_owner(&self) -> Option<DomRoot<HTMLFormElement>> {
        self.form_owner.get()
    }

    fn form_owner_unrooted<'a>(&self, no_gc: &'a NoGC) -> Option<UnrootedDom<'a, HTMLFormElement>> {
        self.form_owner.get_unrooted(no_gc)
    }

    fn set_form_owner(&self, _cx: &mut JSContext, form: Option<&HTMLFormElement>) {
        self.form_owner.set(form);
    }

    fn to_html_element(&self) -> &HTMLElement {
        self.upcast::<HTMLElement>()
    }
}

impl Validatable for HTMLSelectElement {
    fn as_element(&self) -> &Element {
        self.upcast()
    }

    fn validity_data(&self) -> &ValidityStateData {
        &self.validity_state
    }

    fn is_instance_validatable(&self, no_gc: &NoGC) -> bool {
        // https://html.spec.whatwg.org/multipage/#enabling-and-disabling-form-controls%3A-the-disabled-attribute%3Abarred-from-constraint-validation
        // https://html.spec.whatwg.org/multipage/#the-datalist-element%3Abarred-from-constraint-validation
        !self.is_form_element_disabled() && !is_barred_by_datalist_ancestor(no_gc, self.upcast())
    }

    fn perform_validation(
        &self,
        cx: &mut JSContext,
        validate_flags: ValidationFlags,
    ) -> ValidationFlags {
        let mut failed_flags = ValidationFlags::empty();

        // https://html.spec.whatwg.org/multipage/#suffering-from-being-missing
        // https://html.spec.whatwg.org/multipage/#the-select-element%3Asuffering-from-being-missing
        if validate_flags.contains(ValidationFlags::VALUE_MISSING) && self.Required() {
            let placeholder = self.get_placeholder_label_option(cx.no_gc());
            let is_value_missing = !self.list_of_options(cx.no_gc()).any(|e| {
                e.Selected() &&
                    placeholder
                        .as_ref()
                        .map(|placeholder| **placeholder != **e)
                        .unwrap_or(true)
            });
            failed_flags.set(ValidationFlags::VALUE_MISSING, is_value_missing);
        }

        failed_flags
    }
}

/// Implements Step 3.2 of <https://html.spec.whatwg.org/multipage/#concept-select-option-list>.
fn skip_descendants_for_list_of_options(no_gc: &NoGC, node: &Node) -> bool {
    // Step 3.2. If any of the following conditions are true:
    //   - node is a select element;
    //   - node is an hr element;
    //   - node is an option element;
    //   - node is a datalist element;
    if node.is::<HTMLSelectElement>() ||
        node.is::<HTMLHRElement>() ||
        node.is::<HTMLOptionElement>() ||
        node.is::<HTMLDataListElement>()
    {
        return true;
    }

    //   - node is an optgroup element and node has an ancestor optgroup in between itself
    //     and select,
    //
    // We shouldn't recurse into them because of the check above and `select` here is the
    // originating select element of this call.
    if node.is::<HTMLOptGroupElement>() &&
        has_ancestor_optgroup_between_self_and_select(no_gc, node)
    {
        return true;
    }

    false
}

fn has_ancestor_optgroup_between_self_and_select(no_gc: &NoGC, node: &Node) -> bool {
    for ancestor in node.ancestors_unrooted(no_gc) {
        if ancestor.is::<HTMLSelectElement>() {
            return false;
        }
        if ancestor.is::<HTMLOptGroupElement>() {
            return true;
        }
    }
    false
}
