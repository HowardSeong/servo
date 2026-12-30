/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use script_bindings::reflector::reflect_dom_object;
use servo_media::streams::MediaStreamType;
use servo_media::streams::registry::MediaStreamId;
use std::cell::Cell;

use crate::dom::bindings::codegen::Bindings::MediaStreamTrackBinding::{
    MediaStreamTrackMethods, MediaStreamTrackState,
};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::html::htmlcanvaselement::HTMLCanvasElement;

#[dom_struct]
pub(crate) struct MediaStreamTrack {
    eventtarget: EventTarget,
    #[no_trace]
    source: MediaStreamId,
    track_id: String,
    ended: Cell<bool>,
    canvas: MutNullableDom<HTMLCanvasElement>,
    rate: Cell<f64>,
    #[no_trace]
    ty: MediaStreamType,
}

impl MediaStreamTrack {
    pub(crate) fn new_inherited(id: MediaStreamId, ty: MediaStreamType) -> MediaStreamTrack {
        MediaStreamTrack {
            eventtarget: EventTarget::new_inherited(),
            source: id,
            track_id: uuid::Uuid::new_v4().to_string(),
            ended: Cell::new(false),
            canvas: MutNullableDom::new(None),
            rate: Cell::new(0.),
            ty,
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        global: &GlobalScope,
        id: MediaStreamId,
        ty: MediaStreamType,
    ) -> DomRoot<MediaStreamTrack> {
        reflect_dom_object(
            cx,
            Box::new(MediaStreamTrack::new_inherited(id, ty)),
            global,
        )
    }

    pub(crate) fn set_canvas(&self, canvas: &HTMLCanvasElement, rate: f64) {
        self.canvas.set(Some(canvas));
        self.rate.set(rate);
    }
    pub(crate) fn canvas(&self) -> Option<DomRoot<HTMLCanvasElement>> {
        self.canvas.get()
    }
    pub(crate) fn rate(&self) -> f64 {
        self.rate.get()
    }

    pub(crate) fn id(&self) -> MediaStreamId {
        self.source
    }

    pub(crate) fn is_live(&self) -> bool {
        !self.ended.get()
    }

    pub(crate) fn ty(&self) -> MediaStreamType {
        self.ty
    }
}

impl MediaStreamTrackMethods<crate::DomTypeHolder> for MediaStreamTrack {
    /// <https://w3c.github.io/mediacapture-main/#dom-mediastreamtrack-kind>
    fn Kind(&self) -> DOMString {
        match self.ty {
            MediaStreamType::Video => DOMString::from_static("video"),
            MediaStreamType::Audio => DOMString::from_static("audio"),
        }
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastreamtrack-id>
    fn Id(&self) -> DOMString {
        self.track_id.clone().into()
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastreamtrack-clone>
    fn Clone(&self, cx: &mut js::context::JSContext) -> DomRoot<MediaStreamTrack> {
        // A clone shares the backend source, but has its own identity and lifecycle.
        let track = MediaStreamTrack::new(cx, &self.global(), self.source, self.ty);
        track.ended.set(self.ended.get());
        if let Some(canvas) = self.canvas() {
            track.set_canvas(&canvas, self.rate());
        }
        track
    }

    fn ReadyState(&self) -> MediaStreamTrackState {
        if self.is_live() {
            MediaStreamTrackState::Live
        } else {
            MediaStreamTrackState::Ended
        }
    }

    fn Stop(&self) {
        self.ended.set(true);
    }
}
