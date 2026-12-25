//! JPEG 2000 MQ arithmetic coder (ISO/IEC 15444-1 Annex C).
//!
//! Each context caches its probability and both transitions.

const QE: [u16; 47] = [
    0x5601, 0x3401, 0x1801, 0x0AC1, 0x0521, 0x0221, 0x5601, 0x5401, 0x4801, 0x3801, 0x3001, 0x2401,
    0x1C01, 0x1601, 0x5601, 0x5401, 0x5101, 0x4801, 0x3801, 0x3401, 0x3001, 0x2801, 0x2401, 0x2201,
    0x1C01, 0x1801, 0x1601, 0x1401, 0x1201, 0x1101, 0x0AC1, 0x09C1, 0x08A1, 0x0521, 0x0441, 0x02A1,
    0x0221, 0x0141, 0x0111, 0x0085, 0x0049, 0x0025, 0x0015, 0x0009, 0x0005, 0x0001, 0x5601,
];

const NMPS: [u8; 47] = [
    1, 2, 3, 4, 5, 38, 7, 8, 9, 10, 11, 12, 13, 29, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26,
    27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 45, 46,
];

const NLPS: [u8; 47] = [
    1, 6, 9, 12, 29, 33, 6, 14, 14, 14, 17, 18, 20, 21, 14, 14, 15, 16, 17, 18, 19, 19, 20, 21, 22,
    23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 46,
];

const SWITCH: [bool; 47] = [
    true, false, false, false, false, false, true, false, false, false, false, false, false, false,
    true, false, false, false, false, false, false, false, false, false, false, false, false,
    false, false, false, false, false, false, false, false, false, false, false, false, false,
    false, false, false, false, false, false, false,
];

pub(crate) const CONTEXT_COUNT: usize = 19;
pub(crate) const CTX_ZC: usize = 0;
pub(crate) const CTX_RUN: usize = 17;
pub(crate) const CTX_UNIFORM: usize = 18;

const PROBABILITY_STATES: [u32; 94] = {
    let mut table = [0; 94];
    let mut index = 0;
    while index < table.len() {
        let state = index / 2;
        let mps = (index & 1) as u32;
        let next_mps = NMPS[state] as u32 * 2 + mps;
        let next_lps = NLPS[state] as u32 * 2 + (mps ^ SWITCH[state] as u32);
        // Qe in bits 0..15, MPS in bit 16, and two 7-bit transition indices.
        table[index] = QE[state] as u32 | (mps << 16) | (next_mps << 17) | (next_lps << 24);
        index += 1;
    }
    table
};

const INITIAL_CONTEXTS: [u32; CONTEXT_COUNT] = {
    let mut states = [PROBABILITY_STATES[0]; CONTEXT_COUNT];
    states[CTX_UNIFORM] = PROBABILITY_STATES[46 * 2];
    states[CTX_RUN] = PROBABILITY_STATES[3 * 2];
    states[CTX_ZC] = PROBABILITY_STATES[4 * 2];
    states
};

#[derive(Debug, Clone)]
pub(crate) struct Contexts {
    states: [u32; CONTEXT_COUNT],
}

impl Default for Contexts {
    fn default() -> Self {
        Self {
            states: INITIAL_CONTEXTS,
        }
    }
}

impl Contexts {
    pub(crate) fn reset(&mut self) {
        self.states = INITIAL_CONTEXTS;
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MqEncoderState {
    a: u32,
    c: u32,
    ct: i32,
}

#[derive(Debug)]
pub(crate) struct MqEncoder {
    data: Vec<u8>,
    a: u32,
    c: u32,
    ct: i32,
    contexts: [u32; CONTEXT_COUNT],
}

impl MqEncoder {
    pub(crate) fn new() -> Self {
        Self {
            data: vec![0],
            a: 0x8000,
            c: 0,
            ct: 12,
            contexts: INITIAL_CONTEXTS,
        }
    }

    pub(crate) fn restart(&mut self, capacity: usize) {
        self.data.clear();
        self.data.reserve(capacity + 1);
        self.data.push(0);
        self.a = 0x8000;
        self.c = 0;
        self.ct = 12;
        self.reset_contexts();
    }

    pub(crate) fn reset_contexts(&mut self) {
        self.contexts = INITIAL_CONTEXTS;
    }

    #[inline(always)]
    pub(crate) fn state(&self) -> MqEncoderState {
        MqEncoderState {
            a: self.a,
            c: self.c,
            ct: self.ct,
        }
    }

    #[inline(always)]
    pub(crate) fn restore_state(&mut self, state: MqEncoderState) {
        self.a = state.a;
        self.c = state.c;
        self.ct = state.ct;
    }

    /// Cold entry point used by tests and single-decision callers.
    #[cfg(test)]
    #[inline]
    pub(crate) fn encode(&mut self, bit: bool, context: usize) {
        let mut state = self.state();
        self.encode_hot(&mut state, bit, context);
        self.restore_state(state);
    }

    /// Encodes one decision while the arithmetic registers live in the
    /// caller's local state. Tier-1 keeps that state across whole passes so
    /// the hot loop does not spill it around every decision.
    #[inline(always)]
    pub(crate) fn encode_hot(&mut self, state: &mut MqEncoderState, bit: bool, context: usize) {
        debug_assert!(context < CONTEXT_COUNT);
        // SAFETY: every caller derives the context from the fixed zero-context
        // tables or the CTX_* constants, all below CONTEXT_COUNT.
        let context_state = unsafe { *self.contexts.get_unchecked(context) };
        let lps = bit != (context_state & 0x1_0000 != 0);
        let qe = context_state & 0xffff;
        let interval = state.a - qe;
        state.a = interval;
        if !lps && interval >= 0x8000 {
            state.c += qe;
            return;
        }
        // With a reduced interval below Qe, MPS and LPS exchange subintervals.
        let select_qe = lps ^ (interval < qe);
        state.a = if select_qe { qe } else { interval };
        state.c += if select_qe { 0 } else { qe };
        let next = if lps {
            context_state >> 24
        } else {
            (context_state >> 17) & 0x7f
        };
        // SAFETY: both transition fields hold a 7-bit state index in 0..94.
        unsafe {
            *self.contexts.get_unchecked_mut(context) =
                *PROBABILITY_STATES.get_unchecked(next as usize);
        }
        self.renorm_hot(state);
    }

    #[inline(always)]
    fn renorm_hot(&mut self, state: &mut MqEncoderState) {
        let mut remaining = state.a.leading_zeros() - 16;
        state.a <<= remaining;
        while remaining >= state.ct as u32 {
            state.c <<= state.ct;
            remaining -= state.ct as u32;
            self.byte_out_hot(state);
        }
        state.c <<= remaining;
        state.ct -= remaining as i32;
    }

    #[inline(always)]
    fn byte_out_hot(&mut self, state: &mut MqEncoderState) {
        // SAFETY: `new`, `restart` and `flush` keep the sentinel byte in `data`.
        let last = self.data.len() - 1;
        let previous = unsafe { self.data.get_unchecked_mut(last) };
        if *previous != 0xFF && state.c & 0x0800_0000 != 0 {
            *previous += 1;
            state.c &= 0x07FF_FFFF;
        }
        if *previous == 0xFF {
            self.data.push((state.c >> 20) as u8);
            state.c &= 0xFFFFF;
            state.ct = 7;
        } else {
            self.data.push((state.c >> 19) as u8);
            state.c &= 0x7FFFF;
            state.ct = 8;
        }
    }

    /// Bytes emitted so far, matching OpenJPEG's `opj_mqc_numbytes()`. The
    /// sentinel and the pending byte are excluded, with wrapping when only
    /// the sentinel is present.
    pub(crate) fn numbytes(&self) -> u32 {
        (self.data.len() as u32).wrapping_sub(2)
    }

    pub(crate) fn flush(&mut self) -> Vec<u8> {
        let mut state = self.state();
        let temp = state.c + state.a;
        state.c |= 0xFFFF;
        if state.c >= temp {
            state.c -= 0x8000;
        }
        state.c <<= state.ct;
        self.byte_out_hot(&mut state);
        state.c <<= state.ct;
        self.byte_out_hot(&mut state);
        self.restore_state(state);
        if self.data.last() == Some(&0xFF) {
            self.data.pop();
        }
        self.data.remove(0);
        std::mem::take(&mut self.data)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MqDecoderState {
    a: u32,
    c: u64,
    ct: i32,
    position: usize,
    current_byte: u8,
}

#[derive(Debug)]
pub(crate) struct MqDecoder<'a> {
    data: &'a [u8],
    position: usize,
    current_byte: u8,
    a: u32,
    c: u64,
    ct: i32,
    contexts: Contexts,
}

impl<'a> MqDecoder<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        let current_byte = data.first().copied().unwrap_or(0xff);
        let mut state = MqDecoderState {
            a: 0x8000,
            c: u64::from(current_byte) << 48,
            ct: 0,
            position: 1,
            current_byte,
        };
        byte_in_state(data, &mut state);
        state.c <<= 7;
        state.ct -= 7;
        state.a = 0x8000;
        Self {
            data,
            position: state.position,
            current_byte: state.current_byte,
            a: state.a,
            c: state.c,
            ct: state.ct,
            contexts: Contexts::default(),
        }
    }

    pub(crate) fn contexts_mut(&mut self) -> &mut Contexts {
        &mut self.contexts
    }

    #[inline(always)]
    pub(crate) fn state(&self) -> MqDecoderState {
        MqDecoderState {
            a: self.a,
            c: self.c,
            ct: self.ct,
            position: self.position,
            current_byte: self.current_byte,
        }
    }

    #[inline(always)]
    #[cfg(test)]
    pub(crate) fn restore_state(&mut self, state: MqDecoderState) {
        self.a = state.a;
        self.c = state.c;
        self.ct = state.ct;
        self.position = state.position;
        self.current_byte = state.current_byte;
    }

    /// Cold entry point used by tests and single-decision callers.
    #[cfg(test)]
    #[inline]
    pub(crate) fn decode(&mut self, context: usize) -> bool {
        let mut state = self.state();
        let bit = self.decode_hot(&mut state, context);
        self.restore_state(state);
        bit
    }

    /// Decodes one decision while the arithmetic registers live in the
    /// caller's local state, avoiding a spill around every decision.
    #[inline(always)]
    pub(crate) fn decode_hot(&mut self, state: &mut MqDecoderState, context: usize) -> bool {
        debug_assert!(context < CONTEXT_COUNT);
        // SAFETY: every caller derives the context from the fixed zero-context
        // tables or the CTX_* constants, all below CONTEXT_COUNT.
        let context_state = unsafe { *self.contexts.states.get_unchecked(context) };
        let mps = context_state & 0x1_0000 != 0;
        let qe = context_state & 0xffff;
        let interval = state.a - qe;
        let threshold = u64::from(qe) << 48;
        let select_qe = state.c < threshold;
        state.a = if select_qe { qe } else { interval };
        if !select_qe {
            state.c -= threshold;
            if interval >= 0x8000 {
                return mps;
            }
        }
        let lps = select_qe ^ (interval < qe);
        let next = if lps {
            context_state >> 24
        } else {
            (context_state >> 17) & 0x7f
        };
        // SAFETY: both transition fields hold a 7-bit state index in 0..94.
        unsafe {
            *self.contexts.states.get_unchecked_mut(context) =
                *PROBABILITY_STATES.get_unchecked(next as usize);
        }
        self.renorm_hot(state);
        mps ^ lps
    }

    #[inline(always)]
    fn renorm_hot(&self, state: &mut MqDecoderState) {
        let shift = state.a.leading_zeros() - 16;
        state.a <<= shift;
        let available = state.ct - shift as i32;
        if available >= 0 {
            state.c <<= shift;
            state.ct = available;
        } else {
            refill_state(self.data, state, shift);
        }
    }
}

#[inline(never)]
fn refill_state(data: &[u8], state: &mut MqDecoderState, mut remaining: u32) {
    while remaining > state.ct as u32 {
        state.c <<= state.ct;
        remaining -= state.ct as u32;
        byte_in_state(data, state);
    }
    state.c <<= remaining;
    state.ct -= remaining as i32;
}

#[inline]
fn byte_in_state(data: &[u8], state: &mut MqDecoderState) {
    // Without an FF prefix, four ordinary bytes can enter C together.
    if state.current_byte != 0xff {
        if let Some(bytes) = data
            .get(state.position..)
            .and_then(|s| s.first_chunk::<4>())
        {
            let word = u32::from_be_bytes(*bytes);
            let inverted = !word;
            if inverted.wrapping_sub(0x0101_0101) & word & 0x8080_8080 == 0 {
                state.c += u64::from(word) << 16;
                state.position += 4;
                state.current_byte = bytes[3];
                state.ct = 32;
                return;
            }
        }
    }
    let next = data.get(state.position).copied().unwrap_or(0xff);
    if state.current_byte == 0xff && next > 0x8f {
        state.c += 0xff00u64 << 32;
        state.ct = 8;
    } else {
        let stuffed = u32::from(state.current_byte == 0xff);
        state.position += 1;
        state.current_byte = next;
        state.c += u64::from(next) << (40 + stuffed);
        state.ct = 8 - stuffed as i32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probability_exchange_preserves_interval_and_context_transition() {
        for (initial_a, bit, expected_a, expected_c, expected_state) in [
            (0x8000, false, 0xac02, 0, 2),
            (0x8000, true, 0xa7fc, 0x15804, 3),
            (0xc000, false, 0xd3fe, 0xac02, 2),
            (0xc000, true, 0xac02, 0, 3),
            (0xd601, false, 0x8000, 0x5601, 0),
        ] {
            let mut encoder = MqEncoder::new();
            encoder.a = initial_a;
            encoder.encode(bit, 1);
            assert_eq!(encoder.a, expected_a);
            assert_eq!(encoder.c, expected_c);
            assert_eq!(encoder.contexts[1], PROBABILITY_STATES[expected_state]);
        }
    }

    #[test]
    fn round_trips_a_mixed_decision_stream() {
        let mut encoder = MqEncoder::new();
        let mut expected = Vec::new();
        let mut seed = 0x1234_5678u32;
        for i in 0..2000 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let bit = seed >> 31 != 0;
            let context = (i * 7 + usize::from(bit)) % CONTEXT_COUNT;
            encoder.encode(bit, context);
            expected.push((context, bit));
        }
        let bytes = encoder.flush();
        let mut decoder = MqDecoder::new(&bytes);
        for (context, bit) in expected {
            assert_eq!(decoder.decode(context), bit, "context={context}");
        }
    }

    #[test]
    fn handles_zero_length_and_truncated_streams() {
        let mut decoder = MqDecoder::new(&[]);
        // The decoder pads with an artificial 0xFF 0xFF terminator.
        let _ = decoder.decode(CTX_UNIFORM);
        let mut decoder = MqDecoder::new(&[0xFF]);
        let _ = decoder.decode(CTX_ZC);
    }

    #[test]
    fn four_byte_refills_match_bytewise_decoding_at_stuffing_and_markers() {
        let data = [
            0x21, 0x66, 0x48, 0x31, 0xe2, 0xff, 0x8f, 0x04, 0x81, 0x2a, 0x3c, 0x7d, 0xff, 0x00,
            0xff, 0x90, 0x01,
        ];
        for end in 0..=data.len() {
            let input = &data[..end];
            let mut batch = MqDecoder::new(input);
            let mut bytewise = MqDecoder::new(&input[..end.min(2)]);
            for i in 0..256 {
                // A decision shifts at most 15 bits. Three bytes suffice even
                // with stuffing, and keep the four-byte refill disabled.
                bytewise.data = &input[..end.min(bytewise.position + 3)];
                let context = (i * 7) % CONTEXT_COUNT;
                assert_eq!(batch.decode(context), bytewise.decode(context), "{end}/{i}");
            }
        }
    }

    #[test]
    fn context_state_round_trips_through_packing() {
        let mut contexts = Contexts::default();
        contexts.reset();
        assert_eq!(contexts.states[CTX_UNIFORM], PROBABILITY_STATES[46 * 2]);
        assert_eq!(contexts.states[CTX_RUN], PROBABILITY_STATES[3 * 2]);
        assert_eq!(contexts.states[CTX_ZC], PROBABILITY_STATES[4 * 2]);
    }
}
