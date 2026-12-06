// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! Persistent PipeWire `Audio/Source` nodes on a dedicated `std::thread`.
//!
//! The thread owns `MainLoopBox`, `ContextBox`, `CoreBox`, and one `StreamBox` per channel.
//! Each RT `process` callback drains its channel's lock-free [`AudioRingConsumer`] into the
//! dequeued buffer (no locks, no allocation). Shutdown arrives over `pipewire::channel`.
//!
//! The engine only sees the [`SourceOutput`] trait, so its decode/routing pipeline is tested
//! hermetically with an in-process output that never touches a PipeWire daemon socket.

use super::ring::{AudioRingConsumer, SAMPLE_RATE};
use crate::types::BridgeError;
use pipewire as pw;
use pw::spa;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Bytes per F32LE mono frame.
const FRAME_BYTES: usize = std::mem::size_of::<f32>();
/// Pre-allocated RT scratch block (frames); larger quanta are rendered in pieces.
const SCRATCH_FRAMES: usize = 8_192;
/// Time allowed for the PipeWire thread to connect and create its nodes.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);

/// One virtual microphone channel handed to an output backend.
pub(crate) struct SourceChannel {
    pub uid: &'static str,
    pub name: &'static str,
    pub consumer: AudioRingConsumer,
}

/// Owner of the RT side of every channel ring. Dropping it tears the outputs down.
pub(crate) trait SourceOutput: Send {
    /// Asynchronous backend failure (PipeWire core/stream error or exited loop), if any.
    fn error(&self) -> Option<String>;
}

/// Builds an output backend around fresh ring consumers; called again to recover from failure.
pub(crate) type OutputFactory =
    Box<dyn Fn(Vec<SourceChannel>) -> Result<Box<dyn SourceOutput>, BridgeError> + Send + Sync>;

/// Control messages for the PipeWire loop thread.
enum Control {
    Quit,
}

/// Running PipeWire thread with its persistent `Audio/Source` nodes.
pub(crate) struct PipeWireSourceThread {
    control: pw::channel::Sender<Control>,
    join: Option<JoinHandle<()>>,
    error: Arc<Mutex<Option<String>>>,
}

impl SourceOutput for PipeWireSourceThread {
    fn error(&self) -> Option<String> {
        let error = self.error.lock().expect("pipewire error lock").clone();
        error.or_else(|| {
            self.join
                .as_ref()
                .is_some_and(JoinHandle::is_finished)
                .then(|| "PipeWire loop thread exited".to_string())
        })
    }
}

impl Drop for PipeWireSourceThread {
    fn drop(&mut self) {
        let _ = self.control.send(Control::Quit);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Spawn the PipeWire thread and block until every node is created (or creation fails).
pub(crate) fn spawn_pipewire_sources(
    channels: Vec<SourceChannel>,
) -> Result<PipeWireSourceThread, BridgeError> {
    let (control_tx, control_rx) = pw::channel::channel::<Control>();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    let error = Arc::new(Mutex::new(None));
    let thread_error = error.clone();
    let join = std::thread::Builder::new()
        .name("openrayneo-pipewire".to_string())
        .spawn(move || {
            if let Err(err) = run_loop(channels, control_rx, &ready_tx, thread_error.clone()) {
                *thread_error.lock().expect("pipewire error lock") = Some(err.clone());
                let _ = ready_tx.send(Err(err));
            }
        })
        .map_err(|e| BridgeError::internal(format!("spawn PipeWire thread: {e}")))?;
    let mut thread = PipeWireSourceThread {
        control: control_tx,
        join: Some(join),
        error,
    };
    match ready_rx.recv_timeout(STARTUP_TIMEOUT) {
        Ok(Ok(())) => Ok(thread),
        Ok(Err(err)) => {
            thread.join.take().map(JoinHandle::join);
            Err(BridgeError::service_unavailable(format!(
                "PipeWire virtual microphone setup failed: {err}"
            )))
        }
        Err(_) => {
            // Detach a thread stuck in connect instead of blocking on join in Drop.
            thread.join.take();
            Err(BridgeError::service_unavailable(
                "PipeWire virtual microphone setup timed out",
            ))
        }
    }
}

/// RT render state owned by one stream's process callback.
struct RenderState {
    consumer: AudioRingConsumer,
    scratch: Vec<f32>,
}

fn run_loop(
    channels: Vec<SourceChannel>,
    control_rx: pw::channel::Receiver<Control>,
    ready_tx: &mpsc::Sender<Result<(), String>>,
    error: Arc<Mutex<Option<String>>>,
) -> Result<(), String> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopBox::new(None).map_err(|e| format!("main loop: {e}"))?;
    let context = pw::context::ContextBox::new(mainloop.loop_(), None)
        .map_err(|e| format!("context: {e}"))?;
    let core = context
        .connect(None)
        .map_err(|e| format!("connect to PipeWire daemon: {e}"))?;

    let main_ptr: *const pw::main_loop::MainLoop = &*mainloop;
    let core_error = error.clone();
    let _core_listener = core
        .add_listener_local()
        .error(move |id, _seq, res, message| {
            *core_error.lock().expect("pipewire error lock") =
                Some(format!("PipeWire core error id={id} res={res}: {message}"));
        })
        .register();

    let mut streams = Vec::with_capacity(channels.len());
    let mut listeners = Vec::with_capacity(channels.len());
    for channel in channels {
        let stream = pw::stream::StreamBox::new(&core, channel.uid, node_properties(&channel))
            .map_err(|e| format!("create stream {}: {e}", channel.uid))?;
        let state_error = error.clone();
        let uid = channel.uid;
        let listener = stream
            .add_local_listener_with_user_data(RenderState {
                consumer: channel.consumer,
                scratch: vec![0.0; SCRATCH_FRAMES],
            })
            .state_changed(move |_, _, _, new| {
                if let pw::stream::StreamState::Error(msg) = new {
                    *state_error.lock().expect("pipewire error lock") =
                        Some(format!("{uid} stream error: {msg}"));
                }
            })
            .process(render_quantum)
            .register()
            .map_err(|e| format!("register stream listener {}: {e}", channel.uid))?;
        let format = mono_f32_format()?;
        let mut params = [spa::pod::Pod::from_bytes(&format).ok_or("invalid format pod")?];
        stream
            .connect(
                spa::utils::Direction::Output,
                None,
                pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS,
                &mut params,
            )
            .map_err(|e| format!("connect stream {}: {e}", channel.uid))?;
        streams.push(stream);
        listeners.push(listener);
    }

    let _control = control_rx.attach(mainloop.loop_(), move |msg| match msg {
        // SAFETY: the main loop outlives this attached receiver (declared earlier, dropped later).
        Control::Quit => unsafe { (*main_ptr).quit() },
    });
    let _ = ready_tx.send(Ok(()));
    mainloop.run();
    drop(listeners);
    drop(streams);
    Ok(())
}

fn node_properties(channel: &SourceChannel) -> pw::properties::PropertiesBox {
    let mut props = pw::properties::PropertiesBox::new();
    props.insert(*pw::keys::MEDIA_TYPE, "Audio");
    props.insert(*pw::keys::MEDIA_CATEGORY, "Capture");
    props.insert(*pw::keys::MEDIA_ROLE, "Communication");
    props.insert(*pw::keys::MEDIA_CLASS, "Audio/Source");
    props.insert(*pw::keys::NODE_NAME, channel.uid);
    props.insert(*pw::keys::NODE_DESCRIPTION, channel.name);
    props.insert(*pw::keys::AUDIO_CHANNELS, "1");
    props.insert(*pw::keys::AUDIO_RATE, SAMPLE_RATE.to_string());
    props.insert(*pw::keys::AUDIO_FORMAT, "F32LE");
    props.insert("audio.position", "MONO");
    props.insert(*pw::keys::NODE_LATENCY, format!("1024/{SAMPLE_RATE}"));
    props
}

fn mono_f32_format() -> Result<Vec<u8>, String> {
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(SAMPLE_RATE);
    info.set_channels(1);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    info.set_position(position);
    let object = spa::pod::Value::Object(spa::pod::Object {
        type_: spa::sys::SPA_TYPE_OBJECT_Format,
        id: spa::sys::SPA_PARAM_EnumFormat,
        properties: info.into(),
    });
    spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &object)
        .map(|(cursor, _)| cursor.into_inner())
        .map_err(|e| format!("serialize format pod: {e:?}"))
}

/// RT process callback: fill one dequeued buffer from the ring. No locks, no allocation.
fn render_quantum(stream: &pw::stream::Stream, state: &mut RenderState) {
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };
    let requested = buffer.requested() as usize;
    let datas = buffer.datas_mut();
    let Some(data) = datas.first_mut() else {
        return;
    };
    let frames = match data.data() {
        Some(bytes) => {
            let capacity = bytes.len() / FRAME_BYTES;
            let frames = if requested > 0 {
                requested.min(capacity)
            } else {
                capacity
            };
            fill_f32le(
                &mut state.consumer,
                &mut state.scratch,
                &mut bytes[..frames * FRAME_BYTES],
            );
            frames
        }
        None => 0,
    };
    let chunk = data.chunk_mut();
    *chunk.offset_mut() = 0;
    *chunk.stride_mut() = FRAME_BYTES as i32;
    *chunk.size_mut() = (frames * FRAME_BYTES) as u32;
}

/// Render ring samples as F32LE bytes through a pre-allocated scratch block.
fn fill_f32le(consumer: &mut AudioRingConsumer, scratch: &mut [f32], bytes: &mut [u8]) {
    for out in bytes.chunks_mut(scratch.len() * FRAME_BYTES) {
        let block = &mut scratch[..out.len() / FRAME_BYTES];
        consumer.render(block);
        for (dst, sample) in out
            .as_chunks_mut::<FRAME_BYTES>()
            .0
            .iter_mut()
            .zip(block.iter())
        {
            dst.copy_from_slice(&sample.to_le_bytes());
        }
    }
}

/// Hermetic in-process output: exposes the consumers so tests pull PCM like the RT callback.
#[cfg(test)]
pub(crate) mod capture {
    use super::*;

    pub type CapturedChannels = Arc<Mutex<Vec<SourceChannel>>>;

    /// Fault injection shared by the factory and every output it builds.
    #[derive(Default)]
    pub struct Faults {
        /// Reported by the live output, like a PipeWire core error after a daemon restart.
        pub core_error: Option<String>,
        /// Makes the next spawn fail (one-shot), like PipeWire still being down.
        pub fail_next_spawn: Option<String>,
        /// Successful spawns so far.
        pub spawns: usize,
        /// Dropped outputs so far (verifies dead backend is torn down before respawn).
        pub drops: usize,
    }

    pub type CaptureFaults = Arc<Mutex<Faults>>;

    pub struct CaptureOutput {
        faults: CaptureFaults,
    }

    impl Drop for CaptureOutput {
        fn drop(&mut self) {
            self.faults.lock().unwrap().drops += 1;
        }
    }

    impl SourceOutput for CaptureOutput {
        fn error(&self) -> Option<String> {
            self.faults.lock().unwrap().core_error.clone()
        }
    }

    /// Factory for `PipeWireAudioEngine::with_output` that stashes consumers in `sink`.
    pub fn factory(sink: CapturedChannels, faults: CaptureFaults) -> OutputFactory {
        Box::new(move |channels| {
            let mut f = faults.lock().unwrap();
            assert_eq!(
                f.drops, f.spawns,
                "previous output must be dropped before respawning"
            );
            if let Some(err) = f.fail_next_spawn.take() {
                return Err(BridgeError::service_unavailable(err));
            }
            f.core_error = None;
            f.spawns += 1;
            *sink.lock().unwrap() = channels;
            Ok(Box::new(CaptureOutput {
                faults: faults.clone(),
            }))
        })
    }

    /// Render `frames` samples from channel `index` as the PipeWire callback would (F32LE bytes).
    pub fn render_bytes(sink: &CapturedChannels, index: usize, frames: usize) -> Vec<f32> {
        let mut guard = sink.lock().unwrap();
        let mut scratch = vec![0.0f32; 256];
        let mut bytes = vec![0xAAu8; frames * FRAME_BYTES];
        fill_f32le(&mut guard[index].consumer, &mut scratch, &mut bytes);
        bytes
            .as_chunks::<FRAME_BYTES>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::ring::audio_ring_pair;
    use super::*;

    #[test]
    fn pipewire_fill_f32le_renders_in_scratch_pieces() {
        let (mut tx, mut rx) = audio_ring_pair();
        let samples: Vec<f32> = (0..3_000).map(|i| i as f32 * 0.25).collect();
        tx.push(&samples);
        let mut scratch = vec![0.0f32; 512];
        let mut bytes = vec![0u8; 2_500 * FRAME_BYTES];
        fill_f32le(&mut rx, &mut scratch, &mut bytes);
        let decoded: Vec<f32> = bytes
            .as_chunks::<FRAME_BYTES>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        assert_eq!(decoded, samples[..2_500]);
        let format = mono_f32_format().expect("format pod");
        assert!(spa::pod::Pod::from_bytes(&format).is_some());
    }
}
