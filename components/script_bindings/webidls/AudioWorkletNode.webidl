/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://webaudio.github.io/web-audio-api/#AudioWorkletNode
[SecureContext, Exposed=Window, Pref="dom_worklet_enabled"]
interface AudioWorkletNode : AudioNode {
    [Throws] constructor(BaseAudioContext context, DOMString name, optional AudioWorkletNodeOptions options = {});
    readonly attribute MessagePort port;
    readonly attribute AudioParamMap parameters;
    attribute EventHandler onprocessorerror;
};

dictionary AudioWorkletNodeOptions : AudioNodeOptions {
    unsigned long numberOfInputs = 1;
    unsigned long numberOfOutputs = 1;
    sequence<unsigned long> outputChannelCount;
    record<DOMString, double> parameterData;
    object processorOptions;
};
