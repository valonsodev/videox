//! Recent packets of a source that cannot seek.

use super::Start;
use anyhow::{Context, Result};
use std::collections::VecDeque;
use videox_core::VideoTrackId;
use videox_native::{Packet, Source};

/// Lets a live stream resume from a recent keyframe after its output changes.
///
/// Only the demux thread touches this cache. It references compressed data,
/// never decoded images. The replay cursor survives a second device
/// replacement even if the first replay has not caught up to the network.
#[derive(Default)]
pub(super) struct LivePackets {
    history: VecDeque<Packet>,
    bytes: usize,
    cursor: usize,
    /// The keyframe that ended the previous pipeline.
    pending: Option<Packet>,
}

impl LivePackets {
    pub fn begin(&mut self, start: Start, video: VideoTrackId, target: i64) {
        if start == Start::Drain && self.is_replaying() {
            // A second reconfiguration interrupted replay at a cached keyframe.
            return;
        }
        if start != Start::Replay {
            self.history.clear();
            self.bytes = 0;
            self.cursor = 0;
            return;
        }
        let key = |p: &Packet| p.stream() == video.index() && p.key;
        self.cursor = self
            .history
            .iter()
            .rposition(|p| key(p) && p.pts.is_some_and(|pts| pts <= target))
            .or_else(|| self.history.iter().position(key))
            .unwrap_or(self.history.len());
    }

    /// Whether the next packet comes from the cache.
    pub fn is_replaying(&self) -> bool {
        self.cursor < self.history.len()
    }

    /// Remember a packet read from the source.
    pub fn retain(&mut self, packet: &Packet, video: VideoTrackId, playhead: i64) {
        const MAX_BYTES: usize = 32 * 1024 * 1024;
        const MAX_PACKETS: usize = 1024;
        // Retire old groups of pictures once a newer keyframe has played.
        let key = |p: &Packet| p.stream() == video.index() && p.key;
        if key(packet)
            && let Some(index) = self
                .history
                .iter()
                .rposition(|p| key(p) && p.pts.is_some_and(|pts| pts <= playhead))
        {
            for old in self.history.drain(..index) {
                self.bytes -= old.size;
            }
        }
        if packet.size <= MAX_BYTES
            && let Some(copy) = packet.try_clone()
        {
            while self.bytes + packet.size > MAX_BYTES || self.history.len() >= MAX_PACKETS {
                let Some(old) = self.history.pop_front() else {
                    break;
                };
                self.bytes -= old.size;
            }
            self.bytes += packet.size;
            self.history.push_back(copy);
        } else {
            // Never replay through a gap in the compressed reference chain.
            self.history.clear();
            self.bytes = 0;
        }
        self.cursor = self.history.len();
    }

    /// The next cached or newly read packet, or `None` at the end of input.
    pub fn next(&mut self, source: &mut Source) -> Result<Option<Packet>> {
        if let Some(packet) = self.history.get(self.cursor) {
            self.cursor += 1;
            return Ok(Some(packet.try_clone().context("retaining live packet")?));
        }
        match self.pending.take() {
            Some(packet) => Ok(Some(packet)),
            None => source.read(),
        }
    }

    /// Return the packet just taken from [`next`](Self::next), so that the
    /// following pipeline starts with it.
    pub fn put_back(&mut self, packet: Packet, replayed: bool) {
        if replayed {
            self.cursor -= 1;
        } else {
            self.pending = Some(packet);
        }
    }
}
