/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;
use servo_arc::Arc;
use style::shared_lock::{Locked, ToCssWithGuard};
use style::stylesheets::import_rule::{ImportLayer, ImportSheet};
use style::stylesheets::{CssRuleType, ImportRule};
use style_traits::ToCss;

use super::cssrule::{CSSRule, SpecificCSSRule};
use super::cssstylesheet::CSSStyleSheet;
use crate::dom::bindings::codegen::Bindings::CSSImportRuleBinding::CSSImportRuleMethods;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::cssgroupingrule::CSSGroupingRule;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct CSSImportRule {
    css_rule: CSSRule,
    child_sheet: MutNullableDom<CSSStyleSheet>,
    #[ignore_malloc_size_of = "Stylo"]
    #[no_trace]
    import_rule: RefCell<Arc<Locked<ImportRule>>>,
}

impl CSSImportRule {
    fn new_inherited(
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        import_rule: Arc<Locked<ImportRule>>,
    ) -> Self {
        CSSImportRule {
            child_sheet: MutNullableDom::new(None),
            css_rule: CSSRule::new_inherited(parent_rule, parent_stylesheet),
            import_rule: RefCell::new(import_rule),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        parent_rule: Option<&CSSGroupingRule>,
        parent_stylesheet: &CSSStyleSheet,
        import_rule: Arc<Locked<ImportRule>>,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self::new_inherited(
                parent_rule,
                parent_stylesheet,
                import_rule,
            )),
            window,
        )
    }

    pub(crate) fn update_rule(&self, import_rule: Arc<Locked<ImportRule>>) {
        *self.import_rule.borrow_mut() = import_rule;
    }
}

impl SpecificCSSRule for CSSImportRule {
    fn ty(&self) -> CssRuleType {
        CssRuleType::Import
    }

    fn get_css(&self) -> DOMString {
        let guard = self.css_rule.shared_lock().read();
        self.import_rule
            .borrow()
            .read_with(&guard)
            .to_css_string(&guard)
            .into()
    }
}

impl CSSImportRuleMethods<crate::DomTypeHolder> for CSSImportRule {
    /// <https://drafts.csswg.org/cssom/#dom-cssimportrule-stylesheet>
    fn GetStyleSheet(&self, cx: &mut JSContext) -> Option<DomRoot<CSSStyleSheet>> {
        let (sheet, href, origin_clean) = {
            let guard = self.css_rule.shared_lock().read();
            let rule = self.import_rule.borrow();
            let rule = rule.read_with(&guard);
            let ImportSheet::Sheet(sheet) = &rule.stylesheet else {
                return None;
            };
            let href = rule.url.url().map(|url| DOMString::from(url.as_str()));
            (sheet.clone(), href, rule.origin_clean)
        };
        if let Some(child) = self.child_sheet.get() {
            if !Arc::ptr_eq(&child.style_stylesheet(), &sheet) {
                let guard = sheet.shared_lock.read();
                child.update_style_stylesheet(&sheet, &guard);
            }
            child.set_origin_clean(origin_clean);
            return Some(child);
        }
        let child = CSSStyleSheet::new(
            cx,
            self.global().as_window(),
            None,
            DOMString::from_static("text/css"),
            href,
            sheet,
            None,
        );
        child.set_origin_clean(origin_clean);
        child.set_owner_rule(&self.css_rule);
        self.child_sheet.set(Some(&child));
        Some(child)
    }

    /// <https://drafts.csswg.org/cssom-1/#dom-cssimportrule-layername>
    fn GetLayerName(&self) -> Option<DOMString> {
        let guard = self.css_rule.shared_lock().read();
        match &self.import_rule.borrow().read_with(&guard).layer {
            ImportLayer::None => None,
            ImportLayer::Anonymous => Some(DOMString::new()),
            ImportLayer::Named(name) => Some(name.to_css_string().into()),
        }
    }
}
