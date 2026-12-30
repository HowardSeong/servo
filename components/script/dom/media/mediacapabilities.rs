/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::RootedPromise;
use crate::dom::bindings::codegen::Bindings::MediaCapabilitiesBinding::{
    ColorGamut, MediaCapabilitiesDecodingInfo, MediaCapabilitiesEncodingInfo,
    MediaCapabilitiesInfo, MediaCapabilitiesMethods, MediaConfiguration,
    MediaDecodingConfiguration, MediaDecodingType, MediaEncodingConfiguration, MediaEncodingType,
    TransferFunction,
};
use crate::dom::bindings::error::Error;
use crate::dom::bindings::root::DomRoot;
use crate::dom::globalscope::GlobalScope;
use crate::dom::mediarecorder::MediaRecorder;
use crate::dom::promise::Promise;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::trace::RootedTraceableBox;
use servo_media::{ServoMedia, SupportsMediaType};

#[dom_struct]
pub(crate) struct MediaCapabilities {
    reflector_: Reflector,
}

impl MediaCapabilities {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
            }),
            global,
        )
    }

    fn valid_type(value: &str, kind: &str) -> bool {
        let Ok(parsed) = value.parse::<mime::Mime>() else {
            return false;
        };
        if value.trim_end().ends_with(';') || parsed.params().count() > 1 {
            return false;
        }
        let Some(codec) = parsed.get_param("codecs") else {
            return parsed.params().count() == 0
                && parsed.type_() == kind
                && !matches!(
                    parsed.subtype().as_str(),
                    "webm" | "mp4" | "ogg" | "matroska" | "x-matroska"
                );
        };
        let codec = codec.as_str().trim().to_ascii_lowercase();
        if codec.is_empty() || codec.contains(',') {
            return false;
        }
        if parsed.essence_str() == "application/ogg" {
            return match codec.as_str() {
                "vorbis" | "opus" | "flac" | "speex" => kind == "audio",
                "theora" | "vp8" | "vp9" => kind == "video",
                _ => false,
            };
        }
        parsed.type_() == kind
    }

    fn valid(config: &MediaConfiguration) -> bool {
        (config.audio.is_some() || config.video.is_some())
            && config
                .audio
                .as_ref()
                .is_none_or(|a| Self::valid_type(&a.contentType.to_string(), "audio"))
            && config.video.as_ref().is_none_or(|v| {
                *v.framerate > 0. && Self::valid_type(&v.contentType.to_string(), "video")
            })
    }

    fn query(config: &MediaConfiguration, check: impl Fn(&str) -> bool) -> MediaCapabilitiesInfo {
        let audio = config.audio.as_ref().is_none_or(|a| {
            check(&a.contentType.to_string()) && !a.spatialRendering.unwrap_or(false)
        });
        let video = config.video.as_ref().is_none_or(|v| {
            // The current compositor only guarantees SDR sRGB output. Decoder
            // availability alone cannot establish HDR or wide gamut support.
            v.width > 0
                && v.height > 0
                && v.hdrMetadataType.is_none()
                && v.colorGamut.is_none_or(|gamut| gamut == ColorGamut::Srgb)
                && v.transferFunction
                    .is_none_or(|transfer| transfer == TransferFunction::Srgb)
                && check(&v.contentType.to_string())
        });
        let supported = audio && video;
        // The backend exposes codec support but no measured throughput or
        // hardware power data. Do not promise acceleration or smooth playback.
        MediaCapabilitiesInfo {
            supported,
            smooth: false,
            powerEfficient: false,
        }
    }
}

impl MediaCapabilitiesMethods<crate::DomTypeHolder> for MediaCapabilities {
    fn EncodingInfo(
        &self,
        cx: &mut CurrentRealm,
        configuration: &MediaEncodingConfiguration,
    ) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        let record = configuration.type_ == MediaEncodingType::Record;
        let incompatible = record
            && configuration.parent.video.as_ref().is_some_and(|v| {
                v.hdrMetadataType.is_some()
                    || v.colorGamut.is_some()
                    || v.transferFunction.is_some()
                    || v.scalabilityMode.is_some()
                    || v.spatialScalability.is_some()
            });
        if incompatible || !Self::valid(&configuration.parent) {
            promise.reject_error(
                cx,
                Error::Type(c"Invalid encoding configuration".to_owned()),
            );
            return promise;
        }
        let valid_video = configuration.parent.video.as_ref().is_none_or(|v| {
            v.width <= 16383 && v.height <= 16383 && !v.hasAlphaChannel.unwrap_or(false)
        });
        let parent = Self::query(&configuration.parent, |mime| {
            record && valid_video && MediaRecorder::supports_type(mime)
        });
        promise.resolve_native(
            cx,
            &MediaCapabilitiesEncodingInfo {
                parent,
                configuration: configuration.clone(),
            },
        );
        promise
    }

    fn DecodingInfo(
        &self,
        cx: &mut CurrentRealm,
        configuration: &MediaDecodingConfiguration,
    ) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        if !Self::valid(&configuration.parent) {
            promise.reject_error(
                cx,
                Error::Type(c"Invalid decoding configuration".to_owned()),
            );
            return promise;
        }
        let parent = Self::query(&configuration.parent, |mime| {
            configuration.keySystemConfiguration.is_none()
                && match configuration.type_ {
                    MediaDecodingType::File => {
                        ServoMedia::get().can_play_type(mime) != SupportsMediaType::No
                    },
                    MediaDecodingType::Media_source => {
                        super::mediasource::MediaSource::supported(mime)
                    },
                    MediaDecodingType::Webrtc => false,
                }
        });
        let result = RootedTraceableBox::new(MediaCapabilitiesDecodingInfo {
            parent,
            configuration: configuration.clone(),
            keySystemAccess: Default::default(),
        });
        promise.resolve_native(cx, &*result);
        promise
    }
}
