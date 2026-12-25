//! AVC parameter sets shared by import and container inspection.
use crate::bitio::BitReader;
use crate::nal::{
    NalError, nal_to_rbsp, read_bit_labeled, read_bits_u8_labeled, read_bits_u16_labeled,
    read_bits_u32_labeled, read_se_labeled, read_ue_labeled,
};
use std::io::{Cursor, Read};

#[cfg_attr(not(feature = "mux"), allow(dead_code))]
pub(crate) struct H264SpsInfo {
    pub(crate) seq_parameter_set_id: u32,
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) profile: u8,
    pub(crate) profile_compatibility: u8,
    pub(crate) level: u8,
    pub(crate) high_profile_fields_enabled: bool,
    pub(crate) separate_colour_plane_flag: bool,
    pub(crate) frame_mbs_only_flag: bool,
    pub(crate) log2_max_frame_num: u8,
    pub(crate) pic_order_cnt_type: u8,
    pub(crate) log2_max_pic_order_cnt_lsb: Option<u8>,
    pub(crate) chroma_format: u8,
    pub(crate) bit_depth_luma_minus8: u8,
    pub(crate) bit_depth_chroma_minus8: u8,
    pub(crate) timing_time_scale: Option<u32>,
    pub(crate) timing_num_units_in_tick: Option<u32>,
    pub(crate) vui_pic_struct_present_flag: bool,
    pub(crate) pixel_aspect_ratio: Option<H264PixelAspectRatio>,
    pub(crate) color_info: Option<H264ColorInfo>,
}

#[cfg_attr(not(feature = "mux"), allow(dead_code))]
pub(crate) struct H264PixelAspectRatio {
    pub(crate) h_spacing: u32,
    pub(crate) v_spacing: u32,
}

#[cfg_attr(not(feature = "mux"), allow(dead_code))]
pub(crate) struct H264ColorInfo {
    pub(crate) colour_primaries: u16,
    pub(crate) transfer_characteristics: u16,
    pub(crate) matrix_coefficients: u16,
    pub(crate) full_range_flag: bool,
}

type H264VuiInfo = (
    Option<u32>,
    Option<u32>,
    bool,
    Option<H264PixelAspectRatio>,
    Option<H264ColorInfo>,
);

pub(crate) fn parse_h264_sps(nal: &[u8], spec: &str) -> Result<H264SpsInfo, NalError> {
    if nal.len() < 4 {
        return Err(NalError::Invalid {
            spec: spec.to_string(),
            message: "H.264 SPS NAL is too short".to_string(),
        });
    }
    let profile = nal[1];
    let rbsp = nal_to_rbsp(&nal[1..]);
    let mut reader = BitReader::new(Cursor::new(rbsp));
    let profile_idc = read_bits_u8(&mut reader, 8, spec)?;
    let profile_compatibility_bits = read_bits_u8(&mut reader, 8, spec)?;
    let level_idc = read_bits_u8(&mut reader, 8, spec)?;
    let seq_parameter_set_id = read_ue(&mut reader, spec)?;

    let mut chroma_format_idc = 1_u8;
    let mut bit_depth_luma_minus8 = 0_u8;
    let mut bit_depth_chroma_minus8 = 0_u8;
    let mut high_profile_fields_enabled = false;
    let mut separate_colour_plane_flag = false;
    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        high_profile_fields_enabled = true;
        chroma_format_idc =
            u8::try_from(read_ue(&mut reader, spec)?).map_err(|_| NalError::Invalid {
                spec: spec.to_string(),
                message: "H.264 chroma format does not fit in u8".to_string(),
            })?;
        if chroma_format_idc == 3 {
            separate_colour_plane_flag = read_bit(&mut reader, spec)?;
        }
        bit_depth_luma_minus8 =
            u8::try_from(read_ue(&mut reader, spec)?).map_err(|_| NalError::Invalid {
                spec: spec.to_string(),
                message: "H.264 luma bit depth does not fit in u8".to_string(),
            })?;
        bit_depth_chroma_minus8 =
            u8::try_from(read_ue(&mut reader, spec)?).map_err(|_| NalError::Invalid {
                spec: spec.to_string(),
                message: "H.264 chroma bit depth does not fit in u8".to_string(),
            })?;
        let _qpprime_y_zero_transform_bypass_flag = read_bit(&mut reader, spec)?;
        let seq_scaling_matrix_present_flag = read_bit(&mut reader, spec)?;
        if seq_scaling_matrix_present_flag {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for index in 0..count {
                if read_bit(&mut reader, spec)? {
                    skip_scaling_list(&mut reader, if index < 6 { 16 } else { 64 }, spec)?;
                }
            }
        }
    }

    let log2_max_frame_num = u8::try_from(
        read_ue(&mut reader, spec)?
            .checked_add(4)
            .ok_or(NalError::LayoutOverflow("H.264 frame-num width"))?,
    )
    .map_err(|_| NalError::Invalid {
        spec: spec.to_string(),
        message: "H.264 frame-num width does not fit in u8".to_string(),
    })?;
    let pic_order_cnt_type = read_ue(&mut reader, spec)?;
    let mut log2_max_pic_order_cnt_lsb = None;
    if pic_order_cnt_type == 0 {
        log2_max_pic_order_cnt_lsb = Some(
            u8::try_from(
                read_ue(&mut reader, spec)?
                    .checked_add(4)
                    .ok_or(NalError::LayoutOverflow("H.264 POC-LSB width"))?,
            )
            .map_err(|_| NalError::Invalid {
                spec: spec.to_string(),
                message: "H.264 POC-LSB width does not fit in u8".to_string(),
            })?,
        );
    } else if pic_order_cnt_type == 1 {
        let _delta_pic_order_always_zero_flag = read_bit(&mut reader, spec)?;
        let _offset_for_non_ref_pic = read_se(&mut reader, spec)?;
        let _offset_for_top_to_bottom_field = read_se(&mut reader, spec)?;
        let cycle = read_ue(&mut reader, spec)?;
        for _ in 0..cycle {
            let _ = read_se(&mut reader, spec)?;
        }
    }
    let _max_num_ref_frames = read_ue(&mut reader, spec)?;
    let _gaps_in_frame_num_value_allowed_flag = read_bit(&mut reader, spec)?;
    let pic_width_in_mbs_minus1 = read_ue(&mut reader, spec)?;
    let pic_height_in_map_units_minus1 = read_ue(&mut reader, spec)?;
    let frame_mbs_only_flag = read_bit(&mut reader, spec)?;
    if !frame_mbs_only_flag {
        let _mb_adaptive_frame_field_flag = read_bit(&mut reader, spec)?;
    }
    let _direct_8x8_inference_flag = read_bit(&mut reader, spec)?;
    let frame_cropping_flag = read_bit(&mut reader, spec)?;
    let (
        frame_crop_left_offset,
        frame_crop_right_offset,
        frame_crop_top_offset,
        frame_crop_bottom_offset,
    ) = if frame_cropping_flag {
        (
            read_ue(&mut reader, spec)?,
            read_ue(&mut reader, spec)?,
            read_ue(&mut reader, spec)?,
            read_ue(&mut reader, spec)?,
        )
    } else {
        (0, 0, 0, 0)
    };

    let vui_parameters_present_flag = read_bit(&mut reader, spec)?;
    let (
        timing_num_units_in_tick,
        timing_time_scale,
        vui_pic_struct_present_flag,
        pixel_aspect_ratio,
        color_info,
    ) = if vui_parameters_present_flag {
        parse_vui_timing(&mut reader, spec)?
    } else {
        (None, None, false, None, None)
    };

    let sub_width_c = match chroma_format_idc {
        0 | 3 => 1_u32,
        _ => 2_u32,
    };
    let sub_height_c = match chroma_format_idc {
        0 => {
            if frame_mbs_only_flag {
                1
            } else {
                2
            }
        }
        1 => {
            if frame_mbs_only_flag {
                2
            } else {
                4
            }
        }
        2 | 3 => {
            if frame_mbs_only_flag {
                1
            } else {
                2
            }
        }
        _ => 1,
    };
    let crop_unit_x = if chroma_format_idc == 0 {
        1
    } else {
        sub_width_c
    };
    let crop_unit_y = if chroma_format_idc == 0 {
        if frame_mbs_only_flag { 2 } else { 4 }
    } else {
        sub_height_c
    };

    let width = pic_width_in_mbs_minus1
        .saturating_add(1)
        .saturating_mul(16)
        .saturating_sub(
            frame_crop_left_offset
                .saturating_add(frame_crop_right_offset)
                .saturating_mul(crop_unit_x),
        );
    let height = pic_height_in_map_units_minus1
        .saturating_add(1)
        .saturating_mul(if frame_mbs_only_flag { 16 } else { 32 })
        .saturating_sub(
            frame_crop_top_offset
                .saturating_add(frame_crop_bottom_offset)
                .saturating_mul(crop_unit_y),
        );

    Ok(H264SpsInfo {
        seq_parameter_set_id,
        width: u16::try_from(width).map_err(|_| NalError::Invalid {
            spec: spec.to_string(),
            message: "H.264 SPS width does not fit in u16".to_string(),
        })?,
        height: u16::try_from(height).map_err(|_| NalError::Invalid {
            spec: spec.to_string(),
            message: "H.264 SPS height does not fit in u16".to_string(),
        })?,
        profile,
        profile_compatibility: profile_compatibility_bits,
        level: level_idc,
        high_profile_fields_enabled,
        separate_colour_plane_flag,
        frame_mbs_only_flag,
        log2_max_frame_num,
        pic_order_cnt_type: u8::try_from(pic_order_cnt_type).map_err(|_| NalError::Invalid {
            spec: spec.to_string(),
            message: "H.264 pic_order_cnt_type does not fit in u8".to_string(),
        })?,
        log2_max_pic_order_cnt_lsb,
        chroma_format: chroma_format_idc,
        bit_depth_luma_minus8,
        bit_depth_chroma_minus8,
        timing_time_scale,
        timing_num_units_in_tick,
        vui_pic_struct_present_flag,
        pixel_aspect_ratio,
        color_info,
    })
}

fn parse_vui_timing<R>(reader: &mut BitReader<R>, spec: &str) -> Result<H264VuiInfo, NalError>
where
    R: Read,
{
    let mut pixel_aspect_ratio = None;
    if read_bit(reader, spec)? {
        let aspect_ratio_idc = read_bits_u8(reader, 8, spec)?;
        if aspect_ratio_idc == 255 {
            let sar_width = read_bits_u16(reader, 16, spec)?;
            let sar_height = read_bits_u16(reader, 16, spec)?;
            if sar_width != 0 && sar_height != 0 && sar_width != sar_height {
                pixel_aspect_ratio = Some(H264PixelAspectRatio {
                    h_spacing: u32::from(sar_width),
                    v_spacing: u32::from(sar_height),
                });
            }
        } else {
            pixel_aspect_ratio = h264_pixel_aspect_ratio_from_idc(aspect_ratio_idc);
        }
    }
    if read_bit(reader, spec)? {
        let _overscan_appropriate_flag = read_bit(reader, spec)?;
    }
    let mut color_info = None;
    if read_bit(reader, spec)? {
        let _video_format = read_bits_u8(reader, 3, spec)?;
        let video_full_range_flag = read_bit(reader, spec)?;
        if read_bit(reader, spec)? {
            color_info = Some(H264ColorInfo {
                colour_primaries: u16::from(read_bits_u8(reader, 8, spec)?),
                transfer_characteristics: u16::from(read_bits_u8(reader, 8, spec)?),
                matrix_coefficients: u16::from(read_bits_u8(reader, 8, spec)?),
                full_range_flag: video_full_range_flag,
            });
        }
    }
    if read_bit(reader, spec)? {
        let _chroma_sample_loc_type_top_field = read_ue(reader, spec)?;
        let _chroma_sample_loc_type_bottom_field = read_ue(reader, spec)?;
    }
    let timing_info_present_flag = read_bit(reader, spec)?;
    let mut num_units_in_tick = None;
    let mut time_scale = None;
    if timing_info_present_flag {
        num_units_in_tick = Some(read_bits_u32(reader, 32, spec)?);
        time_scale = Some(read_bits_u32(reader, 32, spec)?);
        let _fixed_frame_rate_flag = read_bit(reader, spec)?;
    }
    let nal_hrd_parameters_present_flag = read_bit(reader, spec)?;
    if nal_hrd_parameters_present_flag {
        skip_hrd_parameters(reader, spec)?;
    }
    let vcl_hrd_parameters_present_flag = read_bit(reader, spec)?;
    if vcl_hrd_parameters_present_flag {
        skip_hrd_parameters(reader, spec)?;
    }
    if nal_hrd_parameters_present_flag || vcl_hrd_parameters_present_flag {
        let _low_delay_hrd_flag = read_bit(reader, spec)?;
    }
    let pic_struct_present_flag = read_bit(reader, spec)?;
    if read_bit(reader, spec)? {
        skip_bitstream_restrictions(reader, spec)?;
    }
    Ok((
        num_units_in_tick,
        time_scale,
        pic_struct_present_flag,
        pixel_aspect_ratio,
        color_info,
    ))
}

fn skip_hrd_parameters<R>(reader: &mut BitReader<R>, spec: &str) -> Result<(), NalError>
where
    R: Read,
{
    let cpb_cnt_minus1 = read_ue(reader, spec)?;
    let _bit_rate_scale = read_bits_u8(reader, 4, spec)?;
    let _cpb_size_scale = read_bits_u8(reader, 4, spec)?;
    for _ in 0..=cpb_cnt_minus1 {
        let _bit_rate_value_minus1 = read_ue(reader, spec)?;
        let _cpb_size_value_minus1 = read_ue(reader, spec)?;
        let _cbr_flag = read_bit(reader, spec)?;
    }
    let _initial_cpb_removal_delay_length_minus1 = read_bits_u8(reader, 5, spec)?;
    let _cpb_removal_delay_length_minus1 = read_bits_u8(reader, 5, spec)?;
    let _dpb_output_delay_length_minus1 = read_bits_u8(reader, 5, spec)?;
    let _time_offset_length = read_bits_u8(reader, 5, spec)?;
    Ok(())
}

fn skip_bitstream_restrictions<R>(reader: &mut BitReader<R>, spec: &str) -> Result<(), NalError>
where
    R: Read,
{
    let _motion_vectors_over_pic_boundaries_flag = read_bit(reader, spec)?;
    let _max_bytes_per_pic_denom = read_ue(reader, spec)?;
    let _max_bits_per_mb_denom = read_ue(reader, spec)?;
    let _log2_max_mv_length_horizontal = read_ue(reader, spec)?;
    let _log2_max_mv_length_vertical = read_ue(reader, spec)?;
    let _max_num_reorder_frames = read_ue(reader, spec)?;
    let _max_dec_frame_buffering = read_ue(reader, spec)?;
    Ok(())
}

fn h264_pixel_aspect_ratio_from_idc(aspect_ratio_idc: u8) -> Option<H264PixelAspectRatio> {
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
    (h_spacing != v_spacing).then_some(H264PixelAspectRatio {
        h_spacing,
        v_spacing,
    })
}

fn skip_scaling_list<R>(reader: &mut BitReader<R>, size: usize, spec: &str) -> Result<(), NalError>
where
    R: Read,
{
    let mut last_scale = 8_i32;
    let mut next_scale = 8_i32;
    for _ in 0..size {
        if next_scale != 0 {
            let delta_scale = read_se(reader, spec)?;
            next_scale = (last_scale + delta_scale.rem_euclid(256)) % 256;
        }
        last_scale = if next_scale == 0 {
            last_scale
        } else {
            next_scale
        };
    }
    Ok(())
}

pub(crate) fn read_bit<R>(reader: &mut BitReader<R>, spec: &str) -> Result<bool, NalError>
where
    R: Read,
{
    read_bit_labeled(reader, spec, "H.264")
}

pub(crate) fn read_bits_u8<R>(
    reader: &mut BitReader<R>,
    width: usize,
    spec: &str,
) -> Result<u8, NalError>
where
    R: Read,
{
    read_bits_u8_labeled(reader, width, spec, "H.264")
}

pub(crate) fn read_bits_u16<R>(
    reader: &mut BitReader<R>,
    width: usize,
    spec: &str,
) -> Result<u16, NalError>
where
    R: Read,
{
    read_bits_u16_labeled(reader, width, spec, "H.264")
}

pub(crate) fn read_bits_u32<R>(
    reader: &mut BitReader<R>,
    width: usize,
    spec: &str,
) -> Result<u32, NalError>
where
    R: Read,
{
    read_bits_u32_labeled(reader, width, spec, "H.264")
}

pub(crate) fn read_ue<R>(reader: &mut BitReader<R>, spec: &str) -> Result<u32, NalError>
where
    R: Read,
{
    read_ue_labeled(reader, spec, "H.264")
}

pub(crate) fn read_se<R>(reader: &mut BitReader<R>, spec: &str) -> Result<i32, NalError>
where
    R: Read,
{
    read_se_labeled(reader, spec, "H.264")
}
