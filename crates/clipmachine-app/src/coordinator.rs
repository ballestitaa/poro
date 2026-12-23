//! Único dueño del ring buffer. El muxer corre en su propio hilo.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use clipmachine_buffer::ReplayRingBuffer;
use clipmachine_core::{ClipSnapshot, EncodedAudioPacket, EncodedVideoPacket, QpcUs};
use clipmachine_muxer::{ClipMetadata, ClipMuxer, Mp4Muxer};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

use crate::{RecorderError, Stats};

type Reply = Sender<Result<ClipMetadata, RecorderError>>;

pub struct Dump {
    pub end_us: QpcUs,
    pub duration_us: u64,
    pub path: PathBuf,
    pub reply: Reply,
}

pub enum Command {
    Dump(Dump),
    AddTrack(String, rtrb::Consumer<EncodedAudioPacket>),
    RemoveTrack(String),
}

pub fn run(
    mut packets: rtrb::Consumer<EncodedVideoPacket>,
    tracks: Vec<(String, rtrb::Consumer<EncodedAudioPacket>)>,
    commands: Receiver<Command>,
    window_us: u64,
    (width, height): (u32, u32),
    stats: Arc<Stats>,
) {
    let mut ring = ReplayRingBuffer::new(window_us);
    let mut audio = tracks;
    for (name, _) in &audio {
        ring.add_track(name);
    }
    let (mux_tx, mux_rx) = mpsc::sync_channel::<(ClipSnapshot, PathBuf, Reply)>(4);
    let muxer = thread::Builder::new()
        .name("mp4-muxer".into())
        .spawn(move || {
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            for (snapshot, path, reply) in mux_rx {
                let result = Mp4Muxer.write_clip(snapshot, &path).map_err(RecorderError::from);
                let _ = reply.send(result);
            }
        })
        .expect("spawn");

    loop {
        // La cola de vídeo aguanta casi 1 s a 144 fps: despertar 5 veces por segundo sobra. Un
        // comando despierta de inmediato.
        let command = commands.recv_timeout(Duration::from_millis(200));
        while let Ok(packet) = packets.pop() {
            ring.push_video(packet);
        }
        for (name, queue) in &mut audio {
            while let Ok(packet) = queue.pop() {
                ring.push_audio(name, packet);
            }
        }
        stats.ring_bytes.store((ring.video_bytes() + ring.audio_bytes()) as u64, Ordering::Relaxed);
        stats.ring_us.store(ring.duration_us(), Ordering::Relaxed);
        match command {
            Ok(Command::Dump(d)) => match ring.snapshot(d.end_us, d.duration_us, width, height) {
                Some(snapshot) => {
                    // Cola acotada: con 4 clips pendientes el coordinador espera,
                    // nunca el hilo de captura.
                    let _ = mux_tx.send((snapshot, d.path, d.reply));
                }
                None => {
                    let _ = d.reply.send(Err(RecorderError::Empty));
                }
            },
            Ok(Command::AddTrack(name, queue)) => {
                ring.add_track(&name);
                audio.push((name, queue));
            }
            Ok(Command::RemoveTrack(name)) => {
                ring.remove_track(&name);
                audio.retain(|(n, _)| *n != name);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    drop(mux_tx);
    let _ = muxer.join();
}
