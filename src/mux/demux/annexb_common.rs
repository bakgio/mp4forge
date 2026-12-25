use super::super::MuxError;
use super::super::import::{SegmentedMuxSourceSpec, StagedSample};
use crate::nal::NalError;
pub(in crate::mux) use crate::nal::{
    nal_to_rbsp, read_bit_labeled, read_bits_u8_labeled, read_bits_u16_labeled,
    read_bits_u32_labeled, read_se_labeled, read_ue_labeled, skip_bits_labeled,
};

pub(in crate::mux) struct IndexedAnnexBTrack {
    pub(in crate::mux) segmented_source: SegmentedMuxSourceSpec,
    pub(in crate::mux) track_width: u16,
    pub(in crate::mux) track_height: u16,
    pub(in crate::mux) timescale: u32,
    pub(in crate::mux) sample_entry_box: Vec<u8>,
    pub(in crate::mux) source_edit_media_time: Option<u64>,
    pub(in crate::mux) samples: Vec<StagedSample>,
}

#[derive(Clone)]
pub(in crate::mux) struct AnnexBNal {
    pub(in crate::mux) source_offset: u64,
    pub(in crate::mux) bytes: Vec<u8>,
}

#[derive(Default)]
pub(in crate::mux) struct AnnexBNalScanner {
    buffer: Vec<u8>,
    buffer_start_offset: u64,
    next_input_offset: u64,
}

impl AnnexBNalScanner {
    pub(in crate::mux) fn push<F>(&mut self, chunk: &[u8], mut on_nal: F) -> Result<(), MuxError>
    where
        F: FnMut(AnnexBNal) -> Result<(), MuxError>,
    {
        for nal in self.collect(chunk) {
            on_nal(nal)?;
        }
        Ok(())
    }

    pub(in crate::mux) fn finish<F>(&mut self, mut on_nal: F) -> Result<(), MuxError>
    where
        F: FnMut(AnnexBNal) -> Result<(), MuxError>,
    {
        for nal in self.finish_collect() {
            on_nal(nal)?;
        }
        Ok(())
    }

    pub(in crate::mux) fn collect(&mut self, chunk: &[u8]) -> Vec<AnnexBNal> {
        if self.buffer.is_empty() {
            self.buffer_start_offset = self.next_input_offset;
        }
        self.buffer.extend_from_slice(chunk);
        self.next_input_offset = self
            .next_input_offset
            .saturating_add(u64::try_from(chunk.len()).unwrap());
        self.drain_available()
    }

    pub(in crate::mux) fn finish_collect(&mut self) -> Vec<AnnexBNal> {
        let mut nals = self.drain_available();
        if let Some((start, start_len)) = find_annex_b_start_code(&self.buffer) {
            let data_start = start + start_len;
            if data_start < self.buffer.len() {
                let mut data_end = self.buffer.len();
                while data_end > data_start && self.buffer[data_end - 1] == 0 {
                    data_end -= 1;
                }
                if data_end > data_start {
                    nals.push(AnnexBNal {
                        source_offset: self.buffer_start_offset
                            + u64::try_from(data_start).unwrap(),
                        bytes: self.buffer[data_start..data_end].to_vec(),
                    });
                }
            }
        }
        self.buffer.clear();
        nals
    }

    fn drain_available(&mut self) -> Vec<AnnexBNal> {
        let mut nals = Vec::new();
        loop {
            let Some((first_start, first_len)) = find_annex_b_start_code(&self.buffer) else {
                if self.buffer.len() > 3 {
                    let retain_from = self.buffer.len() - 3;
                    self.buffer.drain(..retain_from);
                    self.buffer_start_offset += u64::try_from(retain_from).unwrap();
                }
                break;
            };
            if first_start > 0 {
                self.buffer.drain(..first_start);
                self.buffer_start_offset += u64::try_from(first_start).unwrap();
                continue;
            }
            let Some((next_start, _)) = find_annex_b_start_code(&self.buffer[first_len..])
                .map(|(start, len)| (start + first_len, len))
            else {
                break;
            };
            let data_start = first_len;
            let mut data_end = next_start;
            while data_end > data_start && self.buffer[data_end - 1] == 0 {
                data_end -= 1;
            }
            if data_end > data_start {
                nals.push(AnnexBNal {
                    source_offset: self.buffer_start_offset + u64::try_from(data_start).unwrap(),
                    bytes: self.buffer[data_start..data_end].to_vec(),
                });
            }
            self.buffer.drain(..next_start);
            self.buffer_start_offset += u64::try_from(next_start).unwrap();
        }
        nals
    }
}

pub(in crate::mux) fn find_annex_b_start_code(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut index = 0usize;
    while index + 2 < bytes.len() {
        if index + 3 < bytes.len() && bytes[index..].starts_with(&[0, 0, 0, 1]) {
            return Some((index, 4));
        }
        if bytes[index..].starts_with(&[0, 0, 1]) {
            return Some((index, 3));
        }
        index += 1;
    }
    None
}

pub(in crate::mux) fn push_unique_nal(existing: &mut Vec<Vec<u8>>, nal: Vec<u8>) {
    if !existing.iter().any(|entry| entry == &nal) {
        existing.push(nal);
    }
}

impl From<NalError> for MuxError {
    fn from(error: NalError) -> Self {
        match error {
            NalError::Invalid { spec, message } => Self::UnsupportedTrackImport { spec, message },
            NalError::LayoutOverflow(reason) => Self::LayoutOverflow(reason),
        }
    }
}
