//! HEVC sequence parameter sets shared by import and container inspection.
use crate::bitio::BitReader;
use crate::nal::{
    NalError, nal_to_rbsp, read_bit_labeled, read_bits_u8_labeled, read_bits_u16_labeled,
    read_bits_u32_labeled, read_se_labeled, read_ue_labeled, skip_bits_labeled,
};
use std::io::{Cursor, Read};

#[cfg_attr(not(feature = "mux"), allow(dead_code))]
pub(crate) struct H265SpsInfo {
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) general_profile_space: u8,
    pub(crate) general_tier_flag: bool,
    pub(crate) general_profile_idc: u8,
    pub(crate) general_profile_compatibility: [bool; 32],
    pub(crate) general_constraint_indicator: [u8; 6],
    pub(crate) general_level_idc: u8,
    pub(crate) chroma_format_idc: u8,
    pub(crate) separate_colour_plane_flag: bool,
    pub(crate) bit_depth_luma_minus8: u8,
    pub(crate) bit_depth_chroma_minus8: u8,
    pub(crate) num_temporal_layers: u8,
    pub(crate) temporal_id_nested: u8,
    pub(crate) log2_max_pic_order_cnt_lsb: u8,
    pub(crate) timing_time_scale: Option<u32>,
    pub(crate) timing_num_units_in_tick: Option<u32>,
    pub(crate) timing_ticks_per_picture: Option<u32>,
    pub(crate) pixel_aspect_ratio: Option<H265PixelAspectRatio>,
    pub(crate) color_info: Option<H265ColorInfo>,
}

#[cfg_attr(not(feature = "mux"), allow(dead_code))]
pub(crate) struct H265PixelAspectRatio {
    pub(crate) h_spacing: u32,
    pub(crate) v_spacing: u32,
}

#[cfg_attr(not(feature = "mux"), allow(dead_code))]
pub(crate) struct H265ColorInfo {
    pub(crate) colour_primaries: u16,
    pub(crate) transfer_characteristics: u16,
    pub(crate) matrix_coefficients: u16,
    pub(crate) full_range_flag: bool,
}

type H265VuiInfo = (
    Option<u32>,
    Option<u32>,
    Option<u32>,
    Option<H265PixelAspectRatio>,
    Option<H265ColorInfo>,
);

pub(crate) fn parse_h265_sps_configuration(
    nal: &[u8],
    spec: &str,
) -> Result<H265SpsInfo, NalError> {
    if nal.len() < 3 {
        return Err(NalError::Invalid {
            spec: spec.to_string(),
            message: "H.265 SPS NAL is too short".to_string(),
        });
    }
    let rbsp = nal_to_rbsp(&nal[2..]);
    let mut reader = BitReader::new(Cursor::new(rbsp));
    let _sps_video_parameter_set_id = read_bits_u8_labeled(&mut reader, 4, spec, "H.265")?;
    let max_sub_layers_minus1 = read_bits_u8_labeled(&mut reader, 3, spec, "H.265")?;
    let temporal_id_nested = u8::from(read_bit_labeled(&mut reader, spec, "H.265")?);
    let general_profile_space = read_bits_u8_labeled(&mut reader, 2, spec, "H.265")?;
    let general_tier_flag = read_bit_labeled(&mut reader, spec, "H.265")?;
    let general_profile_idc = read_bits_u8_labeled(&mut reader, 5, spec, "H.265")?;
    let mut general_profile_compatibility = [false; 32];
    for entry in &mut general_profile_compatibility {
        *entry = read_bit_labeled(&mut reader, spec, "H.265")?;
    }
    let mut general_constraint_indicator = [0_u8; 6];
    for entry in &mut general_constraint_indicator {
        *entry = read_bits_u8_labeled(&mut reader, 8, spec, "H.265")?;
    }
    let general_level_idc = read_bits_u8_labeled(&mut reader, 8, spec, "H.265")?;

    let mut sub_layer_profile_present_flags =
        Vec::with_capacity(usize::from(max_sub_layers_minus1));
    let mut sub_layer_level_present_flags = Vec::with_capacity(usize::from(max_sub_layers_minus1));
    for _ in 0..max_sub_layers_minus1 {
        sub_layer_profile_present_flags.push(read_bit_labeled(&mut reader, spec, "H.265")?);
        sub_layer_level_present_flags.push(read_bit_labeled(&mut reader, spec, "H.265")?);
    }
    if max_sub_layers_minus1 > 0 {
        for _ in max_sub_layers_minus1..8 {
            skip_bits_labeled(&mut reader, 2, spec, "H.265")?;
        }
    }
    for (profile_present, level_present) in sub_layer_profile_present_flags
        .into_iter()
        .zip(sub_layer_level_present_flags)
    {
        if profile_present {
            skip_bits_labeled(&mut reader, 88, spec, "H.265")?;
        }
        if level_present {
            skip_bits_labeled(&mut reader, 8, spec, "H.265")?;
        }
    }

    let _sps_seq_parameter_set_id = read_ue_labeled(&mut reader, spec, "H.265")?;
    let chroma_format_idc =
        u8::try_from(read_ue_labeled(&mut reader, spec, "H.265")?).map_err(|_| {
            NalError::Invalid {
                spec: spec.to_string(),
                message: "H.265 chroma format does not fit in u8".to_string(),
            }
        })?;
    let separate_colour_plane_flag = if chroma_format_idc == 3 {
        read_bit_labeled(&mut reader, spec, "H.265")?
    } else {
        false
    };
    let pic_width_in_luma_samples = read_ue_labeled(&mut reader, spec, "H.265")?;
    let pic_height_in_luma_samples = read_ue_labeled(&mut reader, spec, "H.265")?;
    let (conf_win_left_offset, conf_win_right_offset, conf_win_top_offset, conf_win_bottom_offset) =
        if read_bit_labeled(&mut reader, spec, "H.265")? {
            (
                read_ue_labeled(&mut reader, spec, "H.265")?,
                read_ue_labeled(&mut reader, spec, "H.265")?,
                read_ue_labeled(&mut reader, spec, "H.265")?,
                read_ue_labeled(&mut reader, spec, "H.265")?,
            )
        } else {
            (0, 0, 0, 0)
        };
    let bit_depth_luma_minus8 = u8::try_from(read_ue_labeled(&mut reader, spec, "H.265")?)
        .map_err(|_| NalError::Invalid {
            spec: spec.to_string(),
            message: "H.265 luma bit depth does not fit in u8".to_string(),
        })?;
    let bit_depth_chroma_minus8 = u8::try_from(read_ue_labeled(&mut reader, spec, "H.265")?)
        .map_err(|_| NalError::Invalid {
            spec: spec.to_string(),
            message: "H.265 chroma bit depth does not fit in u8".to_string(),
        })?;
    let log2_max_pic_order_cnt_lsb_minus4 = read_ue_labeled(&mut reader, spec, "H.265")?;
    if log2_max_pic_order_cnt_lsb_minus4 > 12 {
        return Err(NalError::Invalid {
            spec: spec.to_string(),
            message: "invalid H.265 picture order count width".into(),
        });
    }
    let sps_sub_layer_ordering_info_present_flag = read_bit_labeled(&mut reader, spec, "H.265")?;
    let sub_layer_ordering_start = if sps_sub_layer_ordering_info_present_flag {
        0
    } else {
        u32::from(max_sub_layers_minus1)
    };
    for _ in sub_layer_ordering_start..=u32::from(max_sub_layers_minus1) {
        let _ = read_ue_labeled(&mut reader, spec, "H.265")?;
        let _ = read_ue_labeled(&mut reader, spec, "H.265")?;
        let _ = read_ue_labeled(&mut reader, spec, "H.265")?;
    }
    let _ = read_ue_labeled(&mut reader, spec, "H.265")?;
    let _ = read_ue_labeled(&mut reader, spec, "H.265")?;
    let _ = read_ue_labeled(&mut reader, spec, "H.265")?;
    let _ = read_ue_labeled(&mut reader, spec, "H.265")?;
    let _ = read_ue_labeled(&mut reader, spec, "H.265")?;
    let _ = read_ue_labeled(&mut reader, spec, "H.265")?;
    let scaling_list_enabled_flag = read_bit_labeled(&mut reader, spec, "H.265")?;
    if scaling_list_enabled_flag && read_bit_labeled(&mut reader, spec, "H.265")? {
        skip_h265_scaling_list_data(&mut reader, spec)?;
    }
    let _amp_enabled_flag = read_bit_labeled(&mut reader, spec, "H.265")?;
    let _sample_adaptive_offset_enabled_flag = read_bit_labeled(&mut reader, spec, "H.265")?;
    let pcm_enabled_flag = read_bit_labeled(&mut reader, spec, "H.265")?;
    if pcm_enabled_flag {
        skip_bits_labeled(&mut reader, 4, spec, "H.265")?;
        skip_bits_labeled(&mut reader, 4, spec, "H.265")?;
        let _ = read_ue_labeled(&mut reader, spec, "H.265")?;
        let _ = read_ue_labeled(&mut reader, spec, "H.265")?;
        let _pcm_loop_filter_disabled_flag = read_bit_labeled(&mut reader, spec, "H.265")?;
    }
    let num_short_term_ref_pic_sets = read_ue_labeled(&mut reader, spec, "H.265")?;
    if num_short_term_ref_pic_sets > 64 {
        return Err(NalError::Invalid {
            spec: spec.to_string(),
            message: "too many H.265 reference picture sets".into(),
        });
    }
    let mut num_delta_pocs = Vec::new();
    for st_rps_idx in 0..num_short_term_ref_pic_sets {
        skip_h265_short_term_ref_pic_set(
            &mut reader,
            st_rps_idx,
            num_short_term_ref_pic_sets,
            &mut num_delta_pocs,
            spec,
        )?;
    }
    if read_bit_labeled(&mut reader, spec, "H.265")? {
        let num_long_term_ref_pics_sps = read_ue_labeled(&mut reader, spec, "H.265")?;
        let lt_ref_pic_bits =
            usize::try_from(log2_max_pic_order_cnt_lsb_minus4.checked_add(4).ok_or(
                NalError::LayoutOverflow("H.265 long-term reference picture width"),
            )?)
            .map_err(|_| NalError::LayoutOverflow("H.265 long-term reference picture width"))?;
        for _ in 0..num_long_term_ref_pics_sps {
            skip_bits_labeled(&mut reader, lt_ref_pic_bits, spec, "H.265")?;
            let _used_by_curr_pic_lt_sps_flag = read_bit_labeled(&mut reader, spec, "H.265")?;
        }
    }
    let _sps_temporal_mvp_enabled_flag = read_bit_labeled(&mut reader, spec, "H.265")?;
    let _strong_intra_smoothing_enabled_flag = read_bit_labeled(&mut reader, spec, "H.265")?;
    let (
        timing_num_units_in_tick,
        timing_time_scale,
        timing_ticks_per_picture,
        pixel_aspect_ratio,
        color_info,
    ) = if read_bit_labeled(&mut reader, spec, "H.265")? {
        parse_h265_vui_timing(&mut reader, spec)?
    } else {
        (None, None, None, None, None)
    };

    let sub_width_c = match chroma_format_idc {
        1 | 2 => 2_u32,
        _ => 1_u32,
    };
    let sub_height_c = match chroma_format_idc {
        1 => 2_u32,
        _ => 1_u32,
    };
    let width = pic_width_in_luma_samples.saturating_sub(
        conf_win_left_offset
            .saturating_add(conf_win_right_offset)
            .saturating_mul(sub_width_c),
    );
    let height = pic_height_in_luma_samples.saturating_sub(
        conf_win_top_offset
            .saturating_add(conf_win_bottom_offset)
            .saturating_mul(sub_height_c),
    );

    Ok(H265SpsInfo {
        width: u16::try_from(width).map_err(|_| NalError::Invalid {
            spec: spec.to_string(),
            message: "H.265 SPS width does not fit in u16".to_string(),
        })?,
        height: u16::try_from(height).map_err(|_| NalError::Invalid {
            spec: spec.to_string(),
            message: "H.265 SPS height does not fit in u16".to_string(),
        })?,
        general_profile_space,
        general_tier_flag,
        general_profile_idc,
        general_profile_compatibility,
        general_constraint_indicator,
        general_level_idc,
        chroma_format_idc,
        separate_colour_plane_flag,
        bit_depth_luma_minus8,
        bit_depth_chroma_minus8,
        num_temporal_layers: max_sub_layers_minus1.saturating_add(1),
        temporal_id_nested,
        log2_max_pic_order_cnt_lsb: u8::try_from(log2_max_pic_order_cnt_lsb_minus4 + 4).map_err(
            |_| NalError::Invalid {
                spec: spec.to_string(),
                message: "H.265 POC width does not fit in u8".to_string(),
            },
        )?,
        timing_time_scale,
        timing_num_units_in_tick,
        timing_ticks_per_picture,
        pixel_aspect_ratio,
        color_info,
    })
}

fn skip_h265_scaling_list_data<R>(reader: &mut BitReader<R>, spec: &str) -> Result<(), NalError>
where
    R: Read,
{
    for size_id in 0..4 {
        let matrix_count = if size_id == 3 { 2 } else { 6 };
        for _ in 0..matrix_count {
            if !read_bit_labeled(reader, spec, "H.265")? {
                let _ = read_ue_labeled(reader, spec, "H.265")?;
                continue;
            }
            let coef_num = 64_usize.min(1_usize << (4 + (size_id * 2)));
            if size_id > 1 {
                let _ = read_se_labeled(reader, spec, "H.265")?;
            }
            for _ in 0..coef_num {
                let _ = read_se_labeled(reader, spec, "H.265")?;
            }
        }
    }
    Ok(())
}

fn skip_h265_short_term_ref_pic_set<R>(
    reader: &mut BitReader<R>,
    st_rps_idx: u32,
    num_short_term_ref_pic_sets: u32,
    num_delta_pocs: &mut Vec<u32>,
    spec: &str,
) -> Result<(), NalError>
where
    R: Read,
{
    let inter_ref_pic_set_prediction_flag = if st_rps_idx != 0 {
        read_bit_labeled(reader, spec, "H.265")?
    } else {
        false
    };
    if inter_ref_pic_set_prediction_flag {
        let delta_idx_minus1 = if st_rps_idx == num_short_term_ref_pic_sets {
            read_ue_labeled(reader, spec, "H.265")?
        } else {
            0
        };
        let ref_rps_idx = st_rps_idx
            .checked_sub(delta_idx_minus1 + 1)
            .ok_or_else(|| NalError::Invalid {
                spec: spec.to_string(),
                message: "H.265 short-term reference picture sets underflowed".to_string(),
            })?;
        let ref_num_delta_pocs = *num_delta_pocs
            .get(usize::try_from(ref_rps_idx).map_err(|_| {
                NalError::LayoutOverflow("H.265 short-term reference picture set index")
            })?)
            .ok_or_else(|| NalError::Invalid {
                spec: spec.to_string(),
                message: "H.265 short-term reference picture sets referenced an unknown set"
                    .to_string(),
            })?;
        let _delta_rps_sign = read_bit_labeled(reader, spec, "H.265")?;
        let _abs_delta_rps_minus1 = read_ue_labeled(reader, spec, "H.265")?;
        let mut resolved_delta_pocs = 0_u32;
        for _ in 0..=ref_num_delta_pocs {
            let used_by_curr_pic_flag = read_bit_labeled(reader, spec, "H.265")?;
            let use_delta_flag = if !used_by_curr_pic_flag {
                read_bit_labeled(reader, spec, "H.265")?
            } else {
                false
            };
            if used_by_curr_pic_flag || use_delta_flag {
                resolved_delta_pocs =
                    resolved_delta_pocs
                        .checked_add(1)
                        .ok_or(NalError::LayoutOverflow(
                            "H.265 short-term reference picture delta count",
                        ))?;
            }
        }
        num_delta_pocs.push(resolved_delta_pocs);
    } else {
        let num_negative_pics = read_ue_labeled(reader, spec, "H.265")?;
        let num_positive_pics = read_ue_labeled(reader, spec, "H.265")?;
        for _ in 0..num_negative_pics {
            let _ = read_ue_labeled(reader, spec, "H.265")?;
            let _used_by_curr_pic_s0_flag = read_bit_labeled(reader, spec, "H.265")?;
        }
        for _ in 0..num_positive_pics {
            let _ = read_ue_labeled(reader, spec, "H.265")?;
            let _used_by_curr_pic_s1_flag = read_bit_labeled(reader, spec, "H.265")?;
        }
        num_delta_pocs.push(num_negative_pics.checked_add(num_positive_pics).ok_or(
            NalError::LayoutOverflow("H.265 short-term reference picture count"),
        )?);
    }
    Ok(())
}

fn parse_h265_vui_timing<R>(reader: &mut BitReader<R>, spec: &str) -> Result<H265VuiInfo, NalError>
where
    R: Read,
{
    let mut pixel_aspect_ratio = None;
    if read_bit_labeled(reader, spec, "H.265")? {
        let aspect_ratio_idc = read_bits_u8_labeled(reader, 8, spec, "H.265")?;
        if aspect_ratio_idc == 255 {
            let sar_width = read_bits_u16_labeled(reader, 16, spec, "H.265")?;
            let sar_height = read_bits_u16_labeled(reader, 16, spec, "H.265")?;
            if sar_width != 0 && sar_height != 0 && sar_width != sar_height {
                pixel_aspect_ratio = Some(H265PixelAspectRatio {
                    h_spacing: u32::from(sar_width),
                    v_spacing: u32::from(sar_height),
                });
            }
        } else {
            pixel_aspect_ratio = h265_pixel_aspect_ratio_from_idc(aspect_ratio_idc);
        }
    }
    if read_bit_labeled(reader, spec, "H.265")? {
        let _overscan_appropriate_flag = read_bit_labeled(reader, spec, "H.265")?;
    }
    let mut color_info = None;
    if read_bit_labeled(reader, spec, "H.265")? {
        let _video_format = read_bits_u8_labeled(reader, 3, spec, "H.265")?;
        let video_full_range_flag = read_bit_labeled(reader, spec, "H.265")?;
        if read_bit_labeled(reader, spec, "H.265")? {
            color_info = Some(H265ColorInfo {
                colour_primaries: u16::from(read_bits_u8_labeled(reader, 8, spec, "H.265")?),
                transfer_characteristics: u16::from(read_bits_u8_labeled(
                    reader, 8, spec, "H.265",
                )?),
                matrix_coefficients: u16::from(read_bits_u8_labeled(reader, 8, spec, "H.265")?),
                full_range_flag: video_full_range_flag,
            });
        }
    }
    if read_bit_labeled(reader, spec, "H.265")? {
        let _ = read_ue_labeled(reader, spec, "H.265")?;
        let _ = read_ue_labeled(reader, spec, "H.265")?;
    }
    let _neutral_chroma_indication_flag = read_bit_labeled(reader, spec, "H.265")?;
    let _field_seq_flag = read_bit_labeled(reader, spec, "H.265")?;
    let _frame_field_info_present_flag = read_bit_labeled(reader, spec, "H.265")?;
    if read_bit_labeled(reader, spec, "H.265")? {
        let _ = read_ue_labeled(reader, spec, "H.265")?;
        let _ = read_ue_labeled(reader, spec, "H.265")?;
        let _ = read_ue_labeled(reader, spec, "H.265")?;
        let _ = read_ue_labeled(reader, spec, "H.265")?;
    }
    if !read_bit_labeled(reader, spec, "H.265")? {
        return Ok((None, None, None, pixel_aspect_ratio, color_info));
    }
    let num_units_in_tick = read_bits_u32_labeled(reader, 32, spec, "H.265")?;
    let time_scale = read_bits_u32_labeled(reader, 32, spec, "H.265")?;
    let ticks_per_picture = if read_bit_labeled(reader, spec, "H.265")? {
        Some(
            read_ue_labeled(reader, spec, "H.265")?
                .checked_add(1)
                .ok_or(NalError::LayoutOverflow(
                    "H.265 ticks-per-picture timing from VUI",
                ))?,
        )
    } else {
        None
    };
    Ok((
        (num_units_in_tick != 0).then_some(num_units_in_tick),
        (time_scale != 0).then_some(time_scale),
        ticks_per_picture,
        pixel_aspect_ratio,
        color_info,
    ))
}

fn h265_pixel_aspect_ratio_from_idc(aspect_ratio_idc: u8) -> Option<H265PixelAspectRatio> {
    let (h_spacing, v_spacing) = match aspect_ratio_idc {
        1 => (1, 1),
        2 => (12, 11),
        3 => (10, 11),
        4 => (16, 11),
        5 => (40, 33),
        6 => (24, 11),
        7 => (20, 11),
        8 => (32, 11),
        9 => (80, 33),
        10 => (18, 11),
        11 => (15, 11),
        12 => (64, 33),
        13 => (160, 99),
        14 => (4, 3),
        15 => (3, 2),
        16 => (2, 1),
        _ => return None,
    };
    (h_spacing != v_spacing).then_some(H265PixelAspectRatio {
        h_spacing,
        v_spacing,
    })
}
