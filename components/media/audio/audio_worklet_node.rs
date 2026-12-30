/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::any::Any;

use malloc_size_of_derive::MallocSizeOf;

use crate::audio_node::{AudioNodeEngine, AudioNodeType, BlockInfo, ChannelInfo};
use crate::block::{Block, Chunk, FRAMES_PER_BLOCK_USIZE, Tick};
use crate::param::{Param, ParamRate, ParamType};

/// The processor lives on its worklet agent. Only audio data and timing
/// cross this boundary. None of the JS heap is owned by the audio graph.
pub trait AudioWorkletProcessor: Send {
    /// Return the processor's active source flag. A failed invocation
    /// permanently silences this node, including any partial output.
    fn process(
        &mut self,
        info: BlockInfo,
        inputs: Chunk,
        outputs: &mut [Block],
        parameters: Vec<Vec<f32>>,
    ) -> Result<bool, ProcessorError>;
}

pub struct ProcessorError;

#[derive(MallocSizeOf)]
pub struct AudioWorkletOptions {
    pub inputs: u32,
    pub parameters: Vec<(f32, f32, f32, ParamRate)>,
    /// None selects the adaptive channel count of a one-in, one-out node.
    pub output_channels: Vec<Option<u8>>,
    #[ignore_malloc_size_of = "Worklet agent owns processor state"]
    pub processor: Box<dyn AudioWorkletProcessor>,
}

#[derive(AudioNodeCommon)]
pub(crate) struct AudioWorkletNode {
    channel_info: ChannelInfo,
    options: AudioWorkletOptions,
    parameters: Vec<Param>,
    active_source: bool,
    failed: bool,
}

impl AudioWorkletNode {
    pub(crate) fn new(options: AudioWorkletOptions, channel_info: ChannelInfo) -> Self {
        let parameters = options
            .parameters
            .iter()
            .map(|&(initial, min, max, rate)| {
                let mut parameter = Param::new(initial);
                parameter.set_range((min, max));
                parameter.set_rate(rate);
                parameter
            })
            .collect();
        Self {
            channel_info,
            options,
            active_source: true,
            parameters,
            failed: false,
        }
    }
}

impl AudioNodeEngine for AudioWorkletNode {
    fn node_type(&self) -> AudioNodeType {
        AudioNodeType::AudioWorkletNode
    }

    fn input_count(&self) -> u32 {
        self.options.inputs
    }

    fn output_count(&self) -> u32 {
        self.options.output_channels.len() as u32
    }

    fn process(&mut self, mut inputs: Chunk, info: &BlockInfo) -> Chunk {
        // Scheduled sources emit implicit silence outside their playback
        // interval. Explicit blocks remain active even if all samples are zero.
        let active_input = inputs.blocks.iter().any(|block| !block.is_silence());
        let render = !self.failed && (self.active_source || active_input);
        let adaptive = inputs
            .blocks
            .first()
            .map_or(1, |block| block.chan_count().max(1));
        let mut outputs = Chunk::default();
        for channels in &self.options.output_channels {
            let channels = channels.unwrap_or(adaptive);
            let mut block = Block::default();
            block.repeat(channels);
            if render {
                block.explicit_silence();
            }
            outputs.blocks.push(block);
        }
        if render {
            for input in &mut inputs.blocks {
                if input.chan_count() > 0 && input.is_silence() {
                    input.explicit_silence();
                }
            }
            let parameters = self
                .parameters
                .iter_mut()
                .map(|param| {
                    let mut samples = Vec::with_capacity(FRAMES_PER_BLOCK_USIZE);
                    for index in 0..FRAMES_PER_BLOCK_USIZE {
                        param.update(info, Tick(index as u64));
                        samples.push(param.value());
                    }
                    if samples.iter().all(|value| *value == samples[0]) {
                        samples.truncate(1);
                    }
                    samples
                })
                .collect();
            match self
                .options
                .processor
                .process(*info, inputs, &mut outputs.blocks, parameters)
            {
                Ok(active) => self.active_source = active,
                Err(_) => {
                    self.failed = true;
                    for block in &mut outputs.blocks {
                        *block = Block::for_channels_explicit(block.chan_count());
                    }
                },
            }
        }
        outputs
    }

    fn get_param(&mut self, id: ParamType) -> &mut Param {
        let ParamType::Worklet(index) = id else {
            unreachable!("Invalid worklet parameter")
        };
        &mut self.parameters[index]
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::{FRAMES_PER_BLOCK_USIZE, Tick};

    struct CopyProcessor;
    impl AudioWorkletProcessor for CopyProcessor {
        fn process(
            &mut self,
            info: BlockInfo,
            inputs: Chunk,
            outputs: &mut [Block],
            _parameters: Vec<Vec<f32>>,
        ) -> Result<bool, ProcessorError> {
            assert_eq!(outputs[1].chan_count(), 2);
            assert_eq!(outputs[1].data_chan(1), &[0.; FRAMES_PER_BLOCK_USIZE]);
            outputs[1].data_chan_mut(0)[0] = info.time as f32;
            let input = &inputs.blocks[0];
            if input.chan_count() == 0 {
                return Ok(false);
            }
            if info.frame == Tick(256) {
                return Err(ProcessorError);
            }
            assert!(info.frame < Tick(256));
            for channel in 0..input.chan_count() {
                outputs[0]
                    .data_chan_mut(channel)
                    .copy_from_slice(input.data_chan(channel));
            }
            Ok(false)
        }
    }

    #[test]
    fn processor_lifetime_channel_mix_and_failure() {
        let options = AudioWorkletOptions {
            inputs: 1,
            parameters: vec![],
            output_channels: vec![None, Some(2)],
            processor: Box::new(CopyProcessor),
        };
        let mut node = AudioWorkletNode::new(options, ChannelInfo::default());
        let render = |node: &mut AudioWorkletNode, frame, block| {
            node.process(
                Chunk::new(block),
                &BlockInfo {
                    frame: Tick(frame),
                    sample_rate: 48000.,
                    time: frame as f64 / 48000.,
                },
            )
        };
        assert_eq!(
            render(&mut node, 0, Block::empty()).blocks[0].chan_count(),
            1
        );
        assert!(render(&mut node, 0, Block::empty()).blocks[1].is_silence());
        let mut stereo = Block::for_channels_explicit(2);
        stereo.data_chan_mut(1)[127] = -0.75;
        let output = render(&mut node, 128, stereo);
        assert_eq!(output.blocks[0].data_chan(1)[127], -0.75);
        assert_eq!(output.blocks[1].data_chan(0)[0], 128. / 48000.);
        assert!(render(&mut node, 256, Block::default()).blocks[1].is_silence());
        let failed = render(&mut node, 256, Block::for_channels_explicit(1));
        assert_eq!(failed.blocks[1].data_chan(0)[0], 0.);
        assert!(render(&mut node, 384, Block::for_channels_explicit(1)).blocks[1].is_silence());
    }
}
