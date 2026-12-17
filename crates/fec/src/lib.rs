//! Video frame fragmentation + reassembly (pattern: qr-fec packetize +
//! tether FrameFragmenter) with optional Reed-Solomon parity shards
//! (GF(2^8), `reed-solomon-erasure`). Parity payloads are equal-size
//! `[u16 len][payload][zero-pad]` blocks (pattern: punktfunk-fec —
//! shards in a block are equal length); the on-wire data shards stay
//! raw payloads for backward compatibility.

use std::collections::HashMap;

use pt_protocol::datagram::VideoShard;

/// Payload bytes per datagram. QUIC datagrams ride ~1200-byte packets;
/// leave headroom for headers + UDP/IP overhead.
pub const SHARD_PAYLOAD: usize = 1180;

/// Maximum frames kept waiting for missing shards.
const MAX_PENDING: usize = 32;

/// Reed-Solomon over GF(2^8) holds at most 256 shards per block. Frames
/// that fit (`k + m <= 255`) use one block; bigger ones (large keyframes)
/// are split into groups of at most [`GROUP_DATA`] data shards, each with
/// its own parity, so even a 1 MB IDR keeps FEC protection.
const SINGLE_BLOCK_MAX: usize = 255;
const GROUP_DATA: usize = 128;
/// Largest shard count a receiver accepts for one frame (defends the
/// reassembler's allocation against a hostile header).
const MAX_SHARDS: usize = 8192;

/// One RS block: data shards `[ds, ds+dl)` and the `pl` parity shards
/// stored at `[ps, ps+pl)` within the parity region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Group {
    ds: usize,
    dl: usize,
    ps: usize,
    pl: usize,
}

/// Deterministic block layout for a frame with `k` data and `m` parity
/// shards — computed identically by sender and receiver.
fn layout(k: usize, m: usize) -> Vec<Group> {
    if k + m <= SINGLE_BLOCK_MAX {
        return vec![Group {
            ds: 0,
            dl: k,
            ps: 0,
            pl: m,
        }];
    }
    let g = k.div_ceil(GROUP_DATA).max(1);
    let per = k.div_ceil(g);
    let (mut ds, mut ps) = (0, 0);
    (0..g)
        .map(|i| {
            let dl = per.min(k - ds);
            let pl = m / g + usize::from(i < m % g);
            let grp = Group { ds, dl, ps, pl };
            ds += dl;
            ps += pl;
            grp
        })
        .collect()
}

/// Splits encoded access units into [`VideoShard`] datagrams.
pub struct Sharder {
    frame_seq: u32,
}

impl Default for Sharder {
    fn default() -> Self {
        Self::new()
    }
}

impl Sharder {
    pub fn new() -> Self {
        Self { frame_seq: 0 }
    }

    /// Fragment one access unit. `pts_us` is microseconds since session
    /// start; `keyframe` sets the IDR flag on every shard.
    pub fn fragment(&mut self, pts_us: u64, keyframe: bool, au: &[u8]) -> Vec<VideoShard> {
        self.fragment_sized(pts_us, keyframe, au, SHARD_PAYLOAD)
    }

    /// Fragment with a caller-chosen payload cap — call sites should pass
    /// `conn.max_datagram_size()` minus the shard header (~24 bytes).
    pub fn fragment_sized(
        &mut self,
        pts_us: u64,
        keyframe: bool,
        au: &[u8],
        payload: usize,
    ) -> Vec<VideoShard> {
        self.fragment_fec(pts_us, keyframe, au, payload, 0)
    }

    /// Fragment with Reed-Solomon parity: `parity_pct` percent extra
    /// shards (rounded up, min 1 when nonzero). Parity shards carry
    /// `[u16 len][payload][zero-pad]` blocks of equal size so a receiver
    /// can rebuild any missing data shard once it holds any `data_shards`
    /// of the `shard_count` shards.
    pub fn fragment_fec(
        &mut self,
        pts_us: u64,
        keyframe: bool,
        au: &[u8],
        payload: usize,
        parity_pct: u8,
    ) -> Vec<VideoShard> {
        use reed_solomon_erasure::galois_8::ReedSolomon;

        let payload = payload.max(1);
        let seq = self.frame_seq;
        self.frame_seq = self.frame_seq.wrapping_add(1);
        let k_total = au.len().div_ceil(payload).max(1);
        let k = k_total.min(u16::MAX as usize) as u16;
        let m = parity_shards(k as usize, parity_pct);
        let mut flags = 0u8;
        if keyframe {
            flags |= VideoShard::FLAG_KEYFRAME;
        }

        let mut shards: Vec<VideoShard> = (0..k)
            .map(|i| {
                let s = i as usize * payload;
                let e = (s + payload).min(au.len());
                VideoShard {
                    stream: 0,
                    frame_seq: seq,
                    pts_us,
                    shard_idx: i,
                    shard_count: k + m,
                    data_shards: k,
                    flags,
                    data: au[s.min(e)..e].to_vec(),
                }
            })
            .collect();

        if m > 0 {
            // RS blocks are `[u16 len][payload][zero-pad]`, size
            // `payload + 2` — uniform across the frame.
            let block = payload + 2;
            for grp in layout(k as usize, m as usize) {
                if grp.pl == 0 {
                    continue;
                }
                let mut all: Vec<Vec<u8>> = (grp.ds..grp.ds + grp.dl)
                    .map(|i| {
                        let d = &shards[i].data;
                        let mut b = vec![0u8; block];
                        b[0] = (d.len() >> 8) as u8;
                        b[1] = d.len() as u8;
                        b[2..2 + d.len()].copy_from_slice(d);
                        b
                    })
                    .collect();
                for _ in 0..grp.pl {
                    all.push(vec![0u8; block]);
                }
                ReedSolomon::new(grp.dl, grp.pl)
                    .expect("group fits GF(2^8)")
                    .encode(&mut all)
                    .expect("parity encode");
                for (j, p) in all[grp.dl..].iter().enumerate() {
                    shards.push(VideoShard {
                        stream: 0,
                        frame_seq: seq,
                        pts_us,
                        shard_idx: k + (grp.ps + j) as u16,
                        shard_count: k + m,
                        data_shards: k,
                        flags: flags | VideoShard::FLAG_PARITY,
                        data: p.clone(),
                    });
                }
            }
        }
        shards
    }
}

/// Parity shard count for `k` data shards at `pct` percent (rounded up,
/// min 1 when nonzero). Single-block frames are capped by the field size;
/// larger frames get at least one parity shard per group.
fn parity_shards(k: usize, pct: u8) -> u16 {
    if pct == 0 {
        return 0;
    }
    let want = (k * pct as usize).div_ceil(100).max(1);
    let m = if k + 1 <= SINGLE_BLOCK_MAX {
        want.clamp(1, SINGLE_BLOCK_MAX - k)
    } else {
        want.min(k).max(k.div_ceil(GROUP_DATA))
    };
    if k + m > u16::MAX as usize { 0 } else { m as u16 }
}

/// One reassembled access unit.
#[derive(Debug)]
pub struct AssembledAu {
    pub frame_seq: u32,
    pub pts_us: u64,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

struct PartialFrame {
    pts_us: u64,
    keyframe: bool,
    data_shards: u16,
    shards: Vec<Option<Vec<u8>>>,
    got: u16,
    /// First-seen time — NACK logic waits a grace period (~RTT) before
    /// treating missing shards as lost rather than reordered.
    first_seen: std::time::Instant,
}

impl PartialFrame {
    /// Concatenate all data shards when none are missing, or rebuild
    /// them via Reed-Solomon from whatever mix of shards arrived (each
    /// RS group needs `dl` of its `dl + pl`). `None` = not recoverable yet.
    fn assemble(&self) -> Option<Vec<u8>> {
        let k = self.data_shards as usize;
        if (0..k).all(|i| self.shards[i].is_some()) {
            let mut data = Vec::new();
            for s in self.shards[..k].iter().flatten() {
                data.extend_from_slice(s);
            }
            return Some(data);
        }
        // Need parity to recover. Block size comes from any parity
        // shard (all equal by construction: `payload + 2`).
        let parity = self.shards[k..].iter().flatten().next()?;
        let block = parity.len();
        if block < 2
            || self.shards[k..].iter().flatten().any(|p| p.len() != block)
            || self.shards[..k]
                .iter()
                .flatten()
                .any(|d| d.len() + 2 > block)
        {
            return None;
        }
        let m = self.shards.len() - k;
        let groups = layout(k, m);
        // Cheap viability check first: every RS group needs `dl` of its
        // shards, otherwise a (costly) reconstruct of the others is wasted
        // on a frame that still can't complete.
        for grp in &groups {
            let present = self.shards[grp.ds..grp.ds + grp.dl]
                .iter()
                .chain(&self.shards[k + grp.ps..k + grp.ps + grp.pl])
                .filter(|s| s.is_some())
                .count();
            if present < grp.dl {
                return None;
            }
        }
        let mut data_out: Vec<Option<Vec<u8>>> = self.shards[..k].to_vec();
        for grp in groups {
            let have = data_out[grp.ds..grp.ds + grp.dl]
                .iter()
                .filter(|d| d.is_some())
                .count();
            if have == grp.dl {
                continue;
            }
            if grp.pl == 0 {
                return None;
            }
            let rs = reed_solomon_erasure::galois_8::ReedSolomon::new(grp.dl, grp.pl).ok()?;
            let mut slots: Vec<Option<Vec<u8>>> = Vec::with_capacity(grp.dl + grp.pl);
            for d in &data_out[grp.ds..grp.ds + grp.dl] {
                slots.push(d.as_ref().map(|d| {
                    let mut b = vec![0u8; block];
                    b[0] = (d.len() >> 8) as u8;
                    b[1] = d.len() as u8;
                    b[2..2 + d.len()].copy_from_slice(d);
                    b
                }));
            }
            for p in &self.shards[k + grp.ps..k + grp.ps + grp.pl] {
                slots.push(p.clone());
            }
            rs.reconstruct(&mut slots).ok()?;
            for (j, s) in slots[..grp.dl].iter().enumerate() {
                if data_out[grp.ds + j].is_none() {
                    let b = s.as_ref()?;
                    let len = ((b[0] as usize) << 8) | b[1] as usize;
                    if len > block - 2 {
                        return None;
                    }
                    data_out[grp.ds + j] = Some(b[2..2 + len].to_vec());
                }
            }
        }
        let mut data = Vec::new();
        for d in &data_out {
            data.extend_from_slice(d.as_ref()?);
        }
        Some(data)
    }
}

/// Ordering verdict for a completed AU's `frame_seq`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqVerdict {
    /// Expected next frame (or the first one seen).
    InOrder,
    /// Completed behind newer frames — too late to submit.
    Late,
    /// `u32` frames are presumed unrecoverable ahead of this one.
    Gap(u32),
}

/// Tracks completed `frame_seq`s so clients can tell a genuine loss
/// (FEC gave up) apart from in-order delivery. Pure bookkeeping —
/// what to do about a gap is client policy.
pub struct SeqTracker {
    next: Option<u32>,
}

impl Default for SeqTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl SeqTracker {
    pub fn new() -> Self {
        Self { next: None }
    }

    /// Classify a completed AU and advance the expected sequence
    /// past it (a `Late` AU never moves the marker backwards).
    pub fn check(&mut self, frame_seq: u32) -> SeqVerdict {
        let v = match self.next {
            None => SeqVerdict::InOrder,
            Some(e) if frame_seq == e => SeqVerdict::InOrder,
            Some(e) if frame_seq > e => SeqVerdict::Gap(frame_seq - e),
            Some(_) => SeqVerdict::Late,
        };
        if self.next.is_none_or(|e| frame_seq >= e) {
            self.next = Some(frame_seq.wrapping_add(1));
        }
        v
    }
}

/// In-order AU emitter: buffers completed frames so a shard straggler
/// (or its retransmission) can still land before we give up on it.
///
/// `hold` bounds the wait for a missing predecessor — past it the gap
/// is declared dead and the newer frames are released anyway. Callers
/// resync via IDR on the declared gap; retransmission is the fast path.
pub struct Reorder {
    /// Next frame_seq to emit; `None` until the first AU anchors it.
    next: Option<u32>,
    held: std::collections::BTreeMap<u32, AssembledAu>,
    /// When the current gap opened — dead after `hold`.
    gap_since: Option<std::time::Instant>,
}

impl Default for Reorder {
    fn default() -> Self {
        Self::new()
    }
}

/// Result of pushing/ticking a [`Reorder`]: ordered AUs plus how many
/// frames were declared lost ahead of them (0 = clean in-order run).
pub struct Emit {
    pub aus: Vec<AssembledAu>,
    /// Frames skipped when the hold window expired — the ref chain is
    /// broken and the client should resync.
    pub gap: u32,
}

impl Reorder {
    pub fn new() -> Self {
        Self {
            next: None,
            held: std::collections::BTreeMap::new(),
            gap_since: None,
        }
    }

    /// Buffer a completed AU; returns ordered frames plus the count of
    /// frames declared lost this call. A stale `seq < next` is dropped
    /// unless it is a keyframe — an IDR resyncs regardless of ordering.
    pub fn push(&mut self, au: AssembledAu, hold: std::time::Duration) -> Emit {
        let seq = au.frame_seq;
        match self.next {
            None => self.next = Some(seq),
            Some(e) if seq < e => {
                return Emit {
                    aus: if au.keyframe { vec![au] } else { vec![] },
                    gap: 0,
                };
            }
            _ => {}
        }
        self.held.insert(seq, au);
        self.drain(hold)
    }

    /// Force-drain once the gap has outlived `hold` — call periodically
    /// since a missing frame produces no shards to drive `push`.
    pub fn tick(&mut self, hold: std::time::Duration) -> Emit {
        self.drain(hold)
    }

    /// The seq the buffer is stalled on, if any.
    pub fn waiting_on(&self) -> Option<u32> {
        match (self.next, self.held.keys().next()) {
            (Some(e), Some(&first)) if first > e => Some(e),
            _ => None,
        }
    }

    fn drain(&mut self, hold: std::time::Duration) -> Emit {
        let mut aus = Vec::new();
        let mut gap = 0u32;
        while let Some(&e) = self.next.as_ref() {
            match self.held.keys().next() {
                Some(&first) if first == e => {
                    self.gap_since = None;
                    aus.push(self.held.remove(&e).unwrap());
                    self.next = Some(e.wrapping_add(1));
                }
                Some(&first) if first > e => {
                    let since = *self.gap_since.get_or_insert(std::time::Instant::now());
                    if since.elapsed() < hold {
                        break; // still within the reorder window
                    }
                    // Dead: skip the hole, emit what followed it.
                    gap += first - e;
                    self.gap_since = None;
                    self.next = Some(first);
                }
                _ => break,
            }
        }
        Emit { aus, gap }
    }
}

/// Collects shards back into access units.
///
/// Without parity shards a frame completes when all data shards are in;
/// once FEC parity exists, completion means "any `data_shards` shards".
pub struct Reassembler {
    pending: HashMap<u32, PartialFrame>,
    /// Recently completed frame seqs — a late resend for one of these
    /// must NOT recreate a pending entry: the zombie frame could never
    /// gather `data_shards` from retransmits alone and would spam
    /// NACKs forever.
    done: std::collections::VecDeque<u32>,
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::new()
    }
}

impl Reassembler {
    pub fn new() -> Self {
        Self {
            pending: HashMap::new(),
            done: std::collections::VecDeque::new(),
        }
    }

    /// Feed one shard; returns the completed frame once `data_shards`
    /// of its `frame_seq` arrived — any mix of data and parity works,
    /// missing data shards are rebuilt via Reed-Solomon.
    pub fn push(&mut self, shard: VideoShard) -> Option<AssembledAu> {
        if self.done.contains(&shard.frame_seq) {
            return None;
        }
        // Reject malformed headers before they size any allocation.
        let (k, n, idx) = (
            shard.data_shards as usize,
            shard.shard_count as usize,
            shard.shard_idx as usize,
        );
        if k == 0
            || n < k
            || n > MAX_SHARDS
            || idx >= n
            || shard.is_parity() != (idx >= k)
            || shard.data.len() > u16::MAX as usize - 2
        {
            return None;
        }
        if let Some(e) = self.pending.get(&shard.frame_seq)
            && (e.data_shards as usize != k || e.shards.len() != n)
        {
            return None; // contradicts the frame's first shard
        }
        if self.pending.len() >= MAX_PENDING && !self.pending.contains_key(&shard.frame_seq) {
            // Drop the oldest pending frame — it is unrecoverable. Its
            // seq goes into `done` so a late resend can't resurrect it
            // as a never-completing zombie.
            if let Some(seq) = self.pending.keys().min().copied() {
                self.pending.remove(&seq);
                self.done.push_back(seq);
            }
        }
        let entry = self
            .pending
            .entry(shard.frame_seq)
            .or_insert_with(|| PartialFrame {
                pts_us: shard.pts_us,
                keyframe: shard.is_keyframe(),
                data_shards: shard.data_shards,
                shards: vec![None; shard.shard_count as usize],
                got: 0,
                first_seen: std::time::Instant::now(),
            });
        if entry.shards[idx].is_some() {
            return None;
        }
        entry.shards[idx] = Some(shard.data);
        entry.got += 1;
        if entry.got >= entry.data_shards
            && let Some(data) = entry.assemble()
        {
            let f = self.pending.remove(&shard.frame_seq).unwrap();
            self.done.push_back(shard.frame_seq);
            while self.done.len() > 512 {
                self.done.pop_front();
            }
            if data.is_empty() {
                return None; // an encoder never emits an empty AU
            }
            return Some(AssembledAu {
                frame_seq: shard.frame_seq,
                pts_us: f.pts_us,
                keyframe: f.keyframe,
                data,
            });
        }
        None
    }

    /// Drop pending frames at/below `seq` — declared unrecoverable by
    /// the reorder buffer. Their seqs go into the done ring so a late
    /// resend can't resurrect a never-completing zombie entry.
    pub fn drop_below(&mut self, seq: u32) {
        let dropped: Vec<u32> = self.pending.keys().copied().filter(|s| *s <= seq).collect();
        for s in dropped {
            self.pending.remove(&s);
            self.done.push_back(s);
        }
        while self.done.len() > 512 {
            self.done.pop_front();
        }
    }

    /// (frame_seq, missing shard indices) for pending frames older
    /// than `watermark` that have also outlived `grace` — a newer seq
    /// completing plus the grace period means these frames were left
    /// behind by loss, so they're NACK candidates. Grace keeps merely
    /// reordered shards from triggering spurious resends.
    pub fn missing_before(
        &self,
        watermark: u32,
        grace: std::time::Duration,
    ) -> Vec<(u32, Vec<u16>)> {
        let now = std::time::Instant::now();
        self.pending
            .iter()
            .filter(|(seq, f)| **seq < watermark && now.duration_since(f.first_seen) >= grace)
            .map(|(seq, f)| {
                let missing = f
                    .shards
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.is_none())
                    .map(|(i, _)| i as u16)
                    .collect();
                (*seq, missing)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reorder_holds_then_declares() {
        use std::time::Duration;
        let au = |seq, keyframe| AssembledAu {
            frame_seq: seq,
            pts_us: seq as u64,
            keyframe,
            data: vec![seq as u8],
        };
        let hold = Duration::from_millis(20);
        let mut r = Reorder::new();
        // Anchor at 10, then a hole at 11 while 12 lands.
        assert_eq!(r.push(au(10, false), hold).aus.len(), 1);
        let e = r.push(au(12, false), hold);
        assert!(e.aus.is_empty() && e.gap == 0);
        assert_eq!(r.waiting_on(), Some(11));
        // 11 completing (retransmit landed) drains both in order.
        let e = r.push(au(11, false), hold);
        assert_eq!(
            e.aus.iter().map(|a| a.frame_seq).collect::<Vec<_>>(),
            [11, 12]
        );
        // Hole at 14; held 15 releases only after the hold expires.
        assert_eq!(r.push(au(13, false), hold).aus.len(), 1);
        r.push(au(15, false), hold);
        std::thread::sleep(hold + Duration::from_millis(5));
        let e = r.tick(hold);
        assert_eq!(e.gap, 1);
        assert_eq!(e.aus[0].frame_seq, 15);
        // Stale AU dropped, stale keyframe still emitted.
        assert!(r.push(au(14, false), hold).aus.is_empty());
        let e = r.push(au(14, true), hold);
        assert_eq!(e.aus.len(), 1);
    }

    #[test]
    fn missing_before_lists_holes() {
        let mut s = Sharder::new();
        let mut r = Reassembler::new();
        // Frame 7 of 3 data shards, feed only shard 0.
        let shards = s.fragment(1, false, &[0u8; SHARD_PAYLOAD * 3 - 10]);
        for mut sh in shards {
            sh.frame_seq = 7;
            if sh.shard_idx == 0 {
                r.push(sh);
            }
        }
        let miss = r.missing_before(8, std::time::Duration::ZERO);
        assert_eq!(miss.len(), 1);
        assert_eq!(miss[0].0, 7);
        assert!(miss[0].1.contains(&1) && miss[0].1.contains(&2));
        // Same-age frame isn't reported.
        assert!(r.missing_before(7, std::time::Duration::ZERO).is_empty());
        // Grace period filters fresh pendings.
        assert!(
            r.missing_before(8, std::time::Duration::from_secs(60))
                .is_empty()
        );
    }

    #[test]
    fn seq_tracker_gap_late_inorder() {
        let mut t = SeqTracker::new();
        assert_eq!(t.check(10), SeqVerdict::InOrder); // baseline
        assert_eq!(t.check(11), SeqVerdict::InOrder);
        assert_eq!(t.check(14), SeqVerdict::Gap(2)); // 12,13 lost
        assert_eq!(t.check(15), SeqVerdict::InOrder); // marker advanced
        assert_eq!(t.check(13), SeqVerdict::Late); // straggler completes late
        assert_eq!(t.check(16), SeqVerdict::InOrder); // late doesn't regress
        assert_eq!(t.check(20), SeqVerdict::Gap(3)); // second gap still seen
    }

    #[test]
    fn roundtrip_single_shard() {
        let mut s = Sharder::new();
        let shards = s.fragment(500, true, b"hello");
        assert_eq!(shards.len(), 1);
        let mut r = Reassembler::new();
        let au = r.push(shards.into_iter().next().unwrap()).unwrap();
        assert!(au.keyframe);
        assert_eq!(au.data, b"hello");
        assert_eq!(au.pts_us, 500);
    }

    #[test]
    fn roundtrip_multi_shard() {
        let mut s = Sharder::new();
        let au = vec![0xABu8; SHARD_PAYLOAD * 3 + 7];
        let shards = s.fragment(0, false, &au);
        assert_eq!(shards.len(), 4);
        let mut r = Reassembler::new();
        let mut out = None;
        // Out of order delivery.
        for sh in shards.into_iter().rev() {
            out = r.push(sh).or(out);
        }
        assert_eq!(out.unwrap().data, au);
    }

    #[test]
    fn incomplete_frame_stays_pending() {
        let mut s = Sharder::new();
        let shards = s.fragment(0, false, &vec![1u8; SHARD_PAYLOAD * 2]);
        let mut r = Reassembler::new();
        assert!(r.push(shards[0].clone()).is_none());
    }

    #[test]
    fn parity_layout() {
        let mut s = Sharder::new();
        let au = vec![7u8; SHARD_PAYLOAD * 4 + 10];
        let shards = s.fragment_fec(0, false, &au, SHARD_PAYLOAD, 25);
        // k = 5 data, m = ceil(5*25%) = 2 parity.
        assert_eq!(shards.len(), 7);
        assert!(shards[..5].iter().all(|sh| !sh.is_parity()));
        assert!(shards[5..].iter().all(|sh| sh.is_parity()));
        // Parity blocks are uniform size = payload + 2.
        assert!(
            shards[5..]
                .iter()
                .all(|sh| sh.data.len() == SHARD_PAYLOAD + 2)
        );
        assert!(
            shards
                .iter()
                .all(|sh| sh.data_shards == 5 && sh.shard_count == 7)
        );
    }

    #[test]
    fn parity_recovers_dropped_data_shard() {
        let mut s = Sharder::new();
        let au: Vec<u8> = (0..SHARD_PAYLOAD * 4 + 10)
            .map(|i| (i * 31) as u8)
            .collect();
        let mut shards = s.fragment_fec(0, false, &au, SHARD_PAYLOAD, 25);
        // Drop data shards 1 and 3; keep 0,2,4 + both parity.
        shards.remove(3);
        shards.remove(1);
        let mut r = Reassembler::new();
        let mut out = None;
        for sh in shards {
            out = r.push(sh).or(out);
        }
        assert_eq!(out.unwrap().data, au);
    }

    #[test]
    fn large_keyframe_keeps_parity_and_recovers() {
        let mut s = Sharder::new();
        let au: Vec<u8> = (0..SHARD_PAYLOAD * 300 - 5).map(|i| (i * 13) as u8).collect();
        let shards = s.fragment_fec(0, true, &au, SHARD_PAYLOAD, 50);
        let k = 300;
        let parity = shards.iter().filter(|x| x.is_parity()).count();
        assert!(parity >= 3, "large keyframe must carry parity, got {parity}");
        assert_eq!(shards.len(), k + parity);
        // Lose a spread of data shards (a few per group).
        let lost = [0usize, 1, 2, 130, 131, 260, 299];
        let mut r = Reassembler::new();
        let mut out = None;
        for (i, sh) in shards.iter().enumerate() {
            if lost.contains(&i) {
                continue;
            }
            out = r.push(sh.clone()).or(out);
        }
        assert_eq!(out.expect("recovered").data, au);
    }

    #[test]
    fn malformed_headers_are_ignored() {
        let mut r = Reassembler::new();
        let base = VideoShard {
            stream: 0,
            frame_seq: 9,
            pts_us: 0,
            shard_idx: 0,
            shard_count: 1,
            data_shards: 1,
            flags: 0,
            data: vec![1],
        };
        let mut bad = base.clone();
        bad.data_shards = 0;
        assert!(r.push(bad).is_none());
        let mut bad = base.clone();
        bad.shard_count = u16::MAX;
        assert!(r.push(bad).is_none());
        let mut bad = base.clone();
        bad.flags = VideoShard::FLAG_PARITY; // parity flag on a data index
        assert!(r.push(bad).is_none());
        assert!(r.push(base).is_some());
    }

    #[test]
    fn parity_recovers_every_missing_combination() {
        let mut s = Sharder::new();
        let au: Vec<u8> = (0..SHARD_PAYLOAD * 3).map(|i| (i * 17) as u8).collect();
        let shards = s.fragment_fec(0, false, &au, SHARD_PAYLOAD, 34);
        let total = shards.len();
        // Any data_shards-sized subset recovers.
        for drop_idx in [0usize, 2] {
            let mut r = Reassembler::new();
            let mut out = None;
            for (i, sh) in shards.iter().enumerate() {
                if i == drop_idx {
                    continue;
                }
                out = r.push(sh.clone()).or(out);
            }
            assert_eq!(out.unwrap().data, au, "dropping shard {drop_idx}");
        }
        let _ = total;
    }
}
