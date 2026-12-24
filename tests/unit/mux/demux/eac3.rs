use super::{Eac3DecoderConfig, eac3_dec3_reserved_bytes};

#[test]
fn eac3_dec3_reserved_bytes_omit_trailing_zero_complexity_byte() {
    let config = Eac3DecoderConfig {
        sample_rate: 48_000,
        channel_count: 2,
        fscod: 0,
        bsid: 16,
        bsmod: 0,
        acmod: 2,
        lfe_on: 0,
        num_dep_sub: 0,
        chan_loc: 0,
        atmos_ec3_ext: 1,
        complexity_index_type: 0,
    };

    assert_eq!(eac3_dec3_reserved_bytes(&config), vec![1]);
}
