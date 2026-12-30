//! Packet layout for the 48 kHz, mono, 10 ms uplink advertised during the handshake.

pub const MICROPHONE_FRAME_BYTES: usize = 40;
pub type MicrophoneFrame = [u8; MICROPHONE_FRAME_BYTES];

#[derive(Default)]
pub(crate) struct MicrophonePackets {
    index: u16,
    history: Option<[MicrophoneFrame; 2]>,
}

impl MicrophonePackets {
    pub(crate) fn reset_history(&mut self) {
        self.history = None;
    }

    pub(crate) fn build(&mut self, fresh: MicrophoneFrame, ps5: bool) -> (Vec<u8>, usize) {
        let header = if ps5 { 20 } else { 19 };
        let mut packet = vec![0; header];
        packet[0] = 3;
        packet[1..3].copy_from_slice(&self.index.to_be_bytes());
        self.index = self.index.wrapping_add(1);
        packet[3..5].copy_from_slice(&self.index.to_be_bytes());
        // Three units total, one source and two previous units for redundancy.
        let units = (2u32 << 16) | ((MICROPHONE_FRAME_BYTES as u32) << 8) | (2 << 4) | 1;
        packet[5..9].copy_from_slice(&units.to_be_bytes());
        packet[9] = 5;
        let [older, previous] = self.history.unwrap_or([fresh; 2]);
        packet.extend_from_slice(&fresh);
        packet.extend_from_slice(&older);
        packet.extend_from_slice(&previous);
        self.history = Some([previous, fresh]);
        (packet, header)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_discards_the_prior_recording_with_sequence_continuity() {
        let mut packets = MicrophonePackets::default();
        let (first, start) = packets.build([1; MICROPHONE_FRAME_BYTES], true);
        assert_eq!(start, 20);
        assert_eq!(&first[..10], &[3, 0, 0, 0, 1, 0, 2, 40, 33, 5]);
        let _ = packets.build([2; MICROPHONE_FRAME_BYTES], true);
        let (third, start) = packets.build([3; MICROPHONE_FRAME_BYTES], true);
        assert_eq!(&third[start..start + 40], &[3; 40]);
        assert_eq!(&third[start + 40..start + 80], &[1; 40]);
        assert_eq!(&third[start + 80..], &[2; 40]);
        packets.reset_history();
        let (resumed, start) = packets.build([4; MICROPHONE_FRAME_BYTES], false);
        assert_eq!(start, 19);
        assert_eq!(&resumed[1..5], &[0, 3, 0, 4]);
        assert_eq!(&resumed[start..], &[4; 120]);
    }
}
