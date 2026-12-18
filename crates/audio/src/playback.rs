//! Playback: cpal output stream fed from a lock-free-ish ring
//! (pattern: tether-audio playback).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::codec::{CHANNELS, FRAME_PCM, SAMPLE_RATE};

/// Plays 48 kHz stereo f32 fed by [`Self::push`]. Underruns play
/// silence; the buffer caps latency at ~100 ms.
pub struct Player {
    _stream: cpal::Stream,
    ring: Arc<Mutex<VecDeque<f32>>>,
}

/// Max buffered samples before oldest audio is dropped (~100 ms).
const RING_CAP: usize = FRAME_PCM * 10;
/// After startup or an underrun, wait for this much audio (~20 ms) before
/// playing again; otherwise a stream that hovers at "one frame behind"
/// underruns on every callback and crackles.
const PREBUFFER: usize = FRAME_PCM * 2;

impl Player {
    /// Open the default output device at 48 kHz stereo f32.
    pub fn new() -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .context("no default output device")?;
        let config = cpal::StreamConfig {
            channels: CHANNELS as u16,
            sample_rate: SAMPLE_RATE,
            buffer_size: cpal::BufferSize::Default,
        };
        let ring: Arc<Mutex<VecDeque<f32>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(RING_CAP)));
        let r = ring.clone();
        let mut primed = false;
        let stream = device
            .build_output_stream(
                &config,
                move |out: &mut [f32], _| {
                    // A poisoned lock must not kill the audio callback.
                    let mut ring = r.lock().unwrap_or_else(|e| e.into_inner());
                    if !primed {
                        if ring.len() < PREBUFFER {
                            out.fill(0.0);
                            return;
                        }
                        primed = true;
                    }
                    for s in out.iter_mut() {
                        match ring.pop_front() {
                            Some(v) => *s = v,
                            None => {
                                *s = 0.0;
                                primed = false; // underrun: refill first
                            }
                        }
                    }
                },
                |e| tracing::warn!("playback: {e}"),
                None,
            )
            .context("build output stream")?;
        stream.play().context("play stream")?;
        Ok(Self {
            _stream: stream,
            ring,
        })
    }

    /// Queue decoded PCM. Trims the oldest audio past `RING_CAP` so a
    /// starving decoder never inflates latency.
    pub fn push(&self, pcm: &[f32]) {
        let mut ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        if ring.len() + pcm.len() > RING_CAP {
            let drop = (ring.len() + pcm.len()) - RING_CAP;
            let n = drop.min(ring.len());
            ring.drain(..n);
        }
        ring.extend(pcm.iter().copied());
    }

    /// Buffered sample count (diagnostics).
    pub fn buffered(&self) -> usize {
        self.ring.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}
