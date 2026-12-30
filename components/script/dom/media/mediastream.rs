/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::rust::HandleObject;
use script_bindings::cell::{DomRefCell, Ref};
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_media::streams::MediaStreamType;
use servo_media::streams::registry::MediaStreamId;
use std::cell::Cell;

use crate::dom::bindings::codegen::Bindings::MediaStreamBinding::MediaStreamMethods;
use crate::dom::bindings::codegen::Bindings::MediaStreamTrackBinding::MediaStreamTrackMethods;
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::media::mediastreamtrack::MediaStreamTrack;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct MediaStream {
    eventtarget: EventTarget,
    stream_id: String,
    revision: Cell<u64>,
    tracks: DomRefCell<Vec<Dom<MediaStreamTrack>>>,
}

impl MediaStream {
    pub(crate) fn new_inherited() -> MediaStream {
        MediaStream {
            eventtarget: EventTarget::new_inherited(),
            stream_id: uuid::Uuid::new_v4().to_string(),
            revision: Cell::new(0),
            tracks: DomRefCell::new(vec![]),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        global: &GlobalScope,
    ) -> DomRoot<MediaStream> {
        Self::new_with_proto(cx, global, None)
    }

    fn new_with_proto(
        cx: &mut js::context::JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
    ) -> DomRoot<MediaStream> {
        reflect_dom_object_with_proto(cx, Box::new(MediaStream::new_inherited()), global, proto)
    }

    pub(crate) fn new_single(
        cx: &mut js::context::JSContext,
        global: &GlobalScope,
        id: MediaStreamId,
        ty: MediaStreamType,
    ) -> DomRoot<MediaStream> {
        let this = Self::new(cx, global);
        let track = MediaStreamTrack::new(cx, global, id, ty);
        this.AddTrack(&track);
        this
    }

    pub(crate) fn get_tracks(&self) -> Ref<'_, [Dom<MediaStreamTrack>]> {
        Ref::map(self.tracks.borrow(), |tracks| &**tracks)
    }

    // Removing and restoring a track within one task also invalidates a recording.
    pub(crate) fn revision(&self) -> u64 {
        self.revision.get()
    }

    pub(crate) fn add_track(&self, track: &MediaStreamTrack) {
        self.tracks.borrow_mut().push(Dom::from_ref(track));
        self.revision.set(self.revision.get().wrapping_add(1));
    }
}

impl MediaStreamMethods<crate::DomTypeHolder> for MediaStream {
    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-constructor>
    fn Constructor(
        cx: &mut js::context::JSContext,
        global: &Window,
        proto: Option<HandleObject>,
    ) -> Fallible<DomRoot<MediaStream>> {
        Ok(MediaStream::new_with_proto(cx, &global.global(), proto))
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-constructor>
    fn Constructor_(
        cx: &mut js::context::JSContext,
        global: &Window,
        proto: Option<HandleObject>,
        stream: &MediaStream,
    ) -> Fallible<DomRoot<MediaStream>> {
        let copy = Self::new_with_proto(cx, &global.global(), proto);
        for track in stream.tracks.borrow().iter() {
            copy.add_track(track);
        }
        Ok(copy)
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-constructor>
    fn Constructor__(
        cx: &mut js::context::JSContext,
        global: &Window,
        proto: Option<HandleObject>,
        tracks: Vec<DomRoot<MediaStreamTrack>>,
    ) -> Fallible<DomRoot<MediaStream>> {
        let new = MediaStream::new_with_proto(cx, &global.global(), proto);
        for track in tracks {
            // this is quadratic, but shouldn't matter much
            // if this becomes a problem we can use a hash map
            new.AddTrack(&track)
        }
        Ok(new)
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-gettracks>
    fn GetTracks(&self) -> Vec<DomRoot<MediaStreamTrack>> {
        self.tracks
            .borrow()
            .iter()
            .map(|x| DomRoot::from_ref(&**x))
            .collect()
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-getaudiotracks>
    fn GetAudioTracks(&self) -> Vec<DomRoot<MediaStreamTrack>> {
        self.tracks
            .borrow()
            .iter()
            .filter(|x| x.ty() == MediaStreamType::Audio)
            .map(|x| DomRoot::from_ref(&**x))
            .collect()
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-getvideotracks>
    fn GetVideoTracks(&self) -> Vec<DomRoot<MediaStreamTrack>> {
        self.tracks
            .borrow()
            .iter()
            .filter(|x| x.ty() == MediaStreamType::Video)
            .map(|x| DomRoot::from_ref(&**x))
            .collect()
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-gettrackbyid>
    fn GetTrackById(&self, id: DOMString) -> Option<DomRoot<MediaStreamTrack>> {
        self.tracks
            .borrow()
            .iter()
            .find(|x| x.Id() == id)
            .map(|x| DomRoot::from_ref(&**x))
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-addtrack>
    fn AddTrack(&self, track: &MediaStreamTrack) {
        let existing = self.tracks.borrow().iter().any(|x| x == &track);

        if existing {
            return;
        }
        self.add_track(track)
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-removetrack>
    fn RemoveTrack(&self, track: &MediaStreamTrack) {
        let mut tracks = self.tracks.borrow_mut();
        if let Some(index) = tracks.iter().position(|item| *item == track) {
            tracks.remove(index);
            self.revision.set(self.revision.get().wrapping_add(1));
        }
    }

    /// <https://w3c.github.io/mediacapture-main/#dom-mediastream-clone>
    fn Clone(&self, cx: &mut js::context::JSContext) -> DomRoot<MediaStream> {
        let copy = Self::new(cx, &self.global());
        for track in self.GetTracks() {
            copy.add_track(&track.Clone(cx));
        }
        copy
    }

    fn Id(&self) -> DOMString {
        self.stream_id.clone().into()
    }

    fn Active(&self) -> bool {
        self.tracks.borrow().iter().any(|track| track.is_live())
    }
}
