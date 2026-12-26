//! Shared addressing rules for clear movie fragments.

use crate::boxes::iso14496_12::{
    TFHD_BASE_DATA_OFFSET_PRESENT, TFHD_DEFAULT_BASE_IS_MOOF, TFHD_DEFAULT_SAMPLE_SIZE_PRESENT,
    TRUN_DATA_OFFSET_PRESENT, TRUN_SAMPLE_SIZE_PRESENT, Tfhd, Trun,
};
use crate::codec::ImmutableBox;
use crate::header::BoxInfo;

pub(crate) fn run_size(run: &Trun, header: &Tfhd, trex_size: u32) -> Option<u64> {
    if run.check_flag(TRUN_SAMPLE_SIZE_PRESENT) {
        return (run.entries.len() == run.sample_count as usize).then(|| {
            run.entries
                .iter()
                .map(|sample| u64::from(sample.sample_size))
                .sum()
        });
    }
    let size = if header.check_flag(TFHD_DEFAULT_SAMPLE_SIZE_PRESENT) {
        header.default_sample_size
    } else {
        trex_size
    };
    (size != 0 || run.sample_count == 0).then(|| u64::from(run.sample_count) * u64::from(size))
}

pub(crate) fn data_base(
    header: &Tfhd,
    moof: &BoxInfo,
    previous_end: u64,
    media: Option<&BoxInfo>,
    first_run: Option<&Trun>,
    trex_size: u32,
) -> u64 {
    if header.check_flag(TFHD_BASE_DATA_OFFSET_PRESENT) {
        return header.base_data_offset;
    }
    if header.check_flag(TFHD_DEFAULT_BASE_IS_MOOF) || previous_end == moof.offset() {
        return moof.offset();
    }
    // Some writers omit the moof-base flag. Fall back only if inheritance
    // cannot fit and the alternate range starts exactly at the prior data end.
    if let (Some(mdat), Some(run)) = (media, first_run)
        && run.check_flag(TRUN_DATA_OFFSET_PRESENT)
        && moof.offset().checked_add_signed(i64::from(run.data_offset)) == Some(previous_end)
        && let Some(size) = run_size(run, header, trex_size)
        && size > 0
        && let Some(end) = mdat.offset().checked_add(mdat.size())
        && previous_end >= mdat.offset().saturating_add(mdat.header_size())
        && size <= end.saturating_sub(previous_end)
        && previous_end
            .checked_add_signed(i64::from(run.data_offset))
            .is_none_or(|start| start > end - size)
    {
        return moof.offset();
    }
    previous_end
}
