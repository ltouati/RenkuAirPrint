// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::wire::{
    AttributeGroup, IPP_VERSION_2_0, IppAttribute, IppMessage, IppValue, OP_CANCEL_JOB,
    OP_CREATE_JOB, OP_GET_JOB_ATTRIBUTES, OP_GET_PRINTER_ATTRIBUTES, OP_PRINT_JOB,
    OP_SEND_DOCUMENT, OP_VALIDATE_JOB, TAG_JOB_ATTRIBUTES, TAG_OPERATION_ATTRIBUTES,
    TAG_PRINTER_ATTRIBUTES,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaSize {
    pub name: String,
    pub width_hundredths_mm: i32,
    pub height_hundredths_mm: i32,
    pub margin_left_hundredths_mm: i32,
    pub margin_right_hundredths_mm: i32,
    pub margin_top_hundredths_mm: i32,
    pub margin_bottom_hundredths_mm: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolution {
    pub x_dpi: i32,
    pub y_dpi: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorMode {
    Monochrome,
    Color,
}

impl ColorMode {
    pub fn as_ipp_keyword(self) -> &'static str {
        match self {
            ColorMode::Monochrome => "monochrome",
            ColorMode::Color => "color",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuplexMode {
    OneSided,
    TwoSidedLongEdge,
    TwoSidedShortEdge,
}

impl DuplexMode {
    pub fn as_ipp_keyword(self) -> &'static str {
        match self {
            DuplexMode::OneSided => "one-sided",
            DuplexMode::TwoSidedLongEdge => "two-sided-long-edge",
            DuplexMode::TwoSidedShortEdge => "two-sided-short-edge",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkerInfo {
    pub name: String,
    pub level: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrinterCapabilities {
    pub name: String,
    pub make_and_model: String,
    pub uuid: Option<String>,
    pub state: i32,
    pub state_reasons: Vec<String>,
    pub document_formats: Vec<String>,
    pub urf_supported: Vec<String>,
    pub pwg_resolutions: Vec<Resolution>,
    pub resolutions: Vec<Resolution>,
    pub media_sizes: Vec<MediaSize>,
    pub default_media: Option<String>,
    pub color_modes: Vec<ColorMode>,
    pub default_color: ColorMode,
    pub duplex_modes: Vec<DuplexMode>,
    pub default_duplex: DuplexMode,
    pub max_copies: i32,
    pub supports_create_job: bool,
    pub markers: Vec<MarkerInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobTicket {
    pub job_name: String,
    pub user_name: String,
    pub document_format: String,
    pub copies: i32,
    pub color_mode: ColorMode,
    pub duplex: DuplexMode,
    pub media_name: Option<String>,
    pub dpi: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobStatus {
    pub job_id: i32,
    pub state: i32,
    pub state_reasons: Vec<String>,
    pub impressions_completed: i32,
}

fn first_str(msg: &IppMessage, group: u8, name: &str) -> Option<String> {
    msg.find_attr(group, name)?
        .values
        .first()?
        .as_str()
        .map(ToString::to_string)
}

fn all_strs(msg: &IppMessage, group: u8, name: &str) -> Vec<String> {
    msg.find_attr(group, name)
        .map(|a| {
            a.values
                .iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_resolutions(msg: &IppMessage, attr_name: &str) -> Vec<Resolution> {
    let mut out = Vec::new();
    if let Some(attr) = msg.find_attr(TAG_PRINTER_ATTRIBUTES, attr_name) {
        for val in &attr.values {
            if let IppValue::Resolution { x, y, units } = val {
                let (x_dpi, y_dpi) = if *units == 4 {
                    // dots per cm -> dpi (i64 to prevent overflow on malicious responses)
                    let xd = (i64::from(*x) * 254) / 100;
                    let yd = (i64::from(*y) * 254) / 100;
                    if let (Ok(xi), Ok(yi)) = (i32::try_from(xd), i32::try_from(yd)) {
                        (xi, yi)
                    } else {
                        continue;
                    }
                } else {
                    (*x, *y)
                };
                if (72..=9600).contains(&x_dpi) && (72..=9600).contains(&y_dpi) {
                    let r = Resolution { x_dpi, y_dpi };
                    if !out.contains(&r) {
                        out.push(r);
                    }
                }
            }
        }
    }
    out
}

fn parse_urf_resolutions(urf: &[String]) -> Vec<Resolution> {
    let mut out = Vec::new();
    for token in urf {
        if let Some(rest) = token.strip_prefix("RS") {
            for part in rest.split('-') {
                if let Ok(dpi) = part.parse::<i32>()
                    && (72..=2400).contains(&dpi)
                {
                    let r = Resolution {
                        x_dpi: dpi,
                        y_dpi: dpi,
                    };
                    if !out.contains(&r) {
                        out.push(r);
                    }
                }
            }
        }
    }
    out
}

fn find_member<'a>(members: &'a [IppAttribute], name: &str) -> Option<&'a IppValue> {
    members
        .iter()
        .find(|m| m.name == name)
        .and_then(|m| m.values.first())
}

fn infer_media_label(w: i32, h: i32) -> String {
    match (w, h) {
        (21000, 29700) => "iso_a4_210x297mm".into(),
        (21590, 27940) => "na_letter_8.5x11in".into(),
        (21590, 35560) => "na_legal_8.5x14in".into(),
        (14800, 21000) => "iso_a5_148x210mm".into(),
        (29700, 42000) => "iso_a3_297x420mm".into(),
        _ => format!("custom_{w}x{h}"),
    }
}

fn media_size_from_keyword(kw: &str) -> Option<MediaSize> {
    let (w, h) = match kw {
        "iso_a4_210x297mm" => (21000, 29700),
        "na_letter_8.5x11in" => (21590, 27940),
        "na_legal_8.5x14in" => (21590, 35560),
        "iso_a5_148x210mm" => (14800, 21000),
        "iso_a3_297x420mm" => (29700, 42000),
        "na_index-4x6_4x6in" => (10160, 15240),
        _ => return None,
    };
    Some(MediaSize {
        name: kw.to_string(),
        width_hundredths_mm: w,
        height_hundredths_mm: h,
        margin_left_hundredths_mm: 423,
        margin_right_hundredths_mm: 423,
        margin_top_hundredths_mm: 423,
        margin_bottom_hundredths_mm: 423,
    })
}

fn parse_media_col_database(msg: &IppMessage) -> Vec<MediaSize> {
    let mut sizes = Vec::new();
    if let Some(attr) = msg.find_attr(TAG_PRINTER_ATTRIBUTES, "media-col-database") {
        for val in &attr.values {
            let IppValue::Collection(members) = val else {
                continue;
            };
            let Some(IppValue::Collection(size_col)) = find_member(members, "media-size") else {
                continue;
            };
            let Some(w) = find_member(size_col, "x-dimension").and_then(IppValue::as_i32) else {
                continue;
            };
            let Some(h) = find_member(size_col, "y-dimension").and_then(IppValue::as_i32) else {
                continue;
            };
            if w <= 0 || h <= 0 {
                continue;
            }
            let ml = find_member(members, "media-left-margin")
                .and_then(IppValue::as_i32)
                .unwrap_or(423);
            let mr = find_member(members, "media-right-margin")
                .and_then(IppValue::as_i32)
                .unwrap_or(423);
            let mt = find_member(members, "media-top-margin")
                .and_then(IppValue::as_i32)
                .unwrap_or(423);
            let mb = find_member(members, "media-bottom-margin")
                .and_then(IppValue::as_i32)
                .unwrap_or(423);
            let name = infer_media_label(w, h);
            if !sizes
                .iter()
                .any(|m: &MediaSize| m.width_hundredths_mm == w && m.height_hundredths_mm == h)
            {
                sizes.push(MediaSize {
                    name,
                    width_hundredths_mm: w,
                    height_hundredths_mm: h,
                    margin_left_hundredths_mm: ml,
                    margin_right_hundredths_mm: mr,
                    margin_top_hundredths_mm: mt,
                    margin_bottom_hundredths_mm: mb,
                });
            }
        }
    }
    if sizes.is_empty() {
        for kw in all_strs(msg, TAG_PRINTER_ATTRIBUTES, "media-supported") {
            if let Some(ms) = media_size_from_keyword(&kw)
                && !sizes.iter().any(|m| m.name == ms.name)
            {
                sizes.push(ms);
            }
        }
    }
    if sizes.is_empty() {
        sizes.push(media_size_from_keyword("iso_a4_210x297mm").unwrap());
        sizes.push(media_size_from_keyword("na_letter_8.5x11in").unwrap());
    }
    sizes
}

impl PrinterCapabilities {
    pub fn from_ipp(msg: &IppMessage) -> Result<Self, String> {
        if !msg.is_ok() {
            return Err(format!("IPP error status: 0x{:04x}", msg.code));
        }
        let name = first_str(msg, TAG_PRINTER_ATTRIBUTES, "printer-name")
            .unwrap_or_else(|| "AirPrint Printer".into());
        let make_and_model = first_str(msg, TAG_PRINTER_ATTRIBUTES, "printer-make-and-model")
            .unwrap_or_else(|| name.clone());
        let uuid = first_str(msg, TAG_PRINTER_ATTRIBUTES, "printer-uuid");
        let state = msg
            .find_attr(TAG_PRINTER_ATTRIBUTES, "printer-state")
            .and_then(|a| a.values.first())
            .and_then(IppValue::as_i32)
            .unwrap_or(3);
        let state_reasons = all_strs(msg, TAG_PRINTER_ATTRIBUTES, "printer-state-reasons");
        let document_formats = all_strs(msg, TAG_PRINTER_ATTRIBUTES, "document-format-supported");
        let urf_supported = all_strs(msg, TAG_PRINTER_ATTRIBUTES, "urf-supported");
        let pwg_resolutions = parse_resolutions(msg, "pwg-raster-document-resolution-supported");
        let mut resolutions = parse_resolutions(msg, "printer-resolution-supported");
        if resolutions.is_empty() {
            resolutions = parse_urf_resolutions(&urf_supported);
        }
        if resolutions.is_empty() {
            resolutions = pwg_resolutions.clone();
        }
        if resolutions.is_empty() {
            resolutions.push(Resolution {
                x_dpi: 300,
                y_dpi: 300,
            });
        }

        let media_sizes = parse_media_col_database(msg);
        let default_media = first_str(msg, TAG_PRINTER_ATTRIBUTES, "media-default")
            .or_else(|| media_sizes.first().map(|m| m.name.clone()));

        let mut color_modes = Vec::new();
        for kw in all_strs(msg, TAG_PRINTER_ATTRIBUTES, "print-color-mode-supported") {
            match kw.as_str() {
                "monochrome" if !color_modes.contains(&ColorMode::Monochrome) => {
                    color_modes.push(ColorMode::Monochrome);
                }
                "color" if !color_modes.contains(&ColorMode::Color) => {
                    color_modes.push(ColorMode::Color);
                }
                _ => {}
            }
        }
        if color_modes.is_empty() {
            if urf_supported.iter().any(|u| u.starts_with("SRGB")) {
                color_modes.push(ColorMode::Color);
            }
            color_modes.push(ColorMode::Monochrome);
        }
        let default_color = match first_str(msg, TAG_PRINTER_ATTRIBUTES, "print-color-mode-default")
            .as_deref()
        {
            Some("color") if color_modes.contains(&ColorMode::Color) => ColorMode::Color,
            Some("monochrome") => ColorMode::Monochrome,
            _ => color_modes.first().copied().unwrap_or(ColorMode::Monochrome),
        };

        let mut duplex_modes = Vec::new();
        for kw in all_strs(msg, TAG_PRINTER_ATTRIBUTES, "sides-supported") {
            let mode = match kw.as_str() {
                "one-sided" => Some(DuplexMode::OneSided),
                "two-sided-long-edge" => Some(DuplexMode::TwoSidedLongEdge),
                "two-sided-short-edge" => Some(DuplexMode::TwoSidedShortEdge),
                _ => None,
            };
            if let Some(m) = mode
                && !duplex_modes.contains(&m)
            {
                duplex_modes.push(m);
            }
        }
        if duplex_modes.is_empty() {
            duplex_modes.push(DuplexMode::OneSided);
        }
        let default_duplex = match first_str(msg, TAG_PRINTER_ATTRIBUTES, "sides-default").as_deref()
        {
            Some("two-sided-long-edge") => DuplexMode::TwoSidedLongEdge,
            Some("two-sided-short-edge") => DuplexMode::TwoSidedShortEdge,
            _ => DuplexMode::OneSided,
        };

        let max_copies = msg
            .find_attr(TAG_PRINTER_ATTRIBUTES, "copies-supported")
            .and_then(|a| a.values.first())
            .and_then(|v| match v {
                IppValue::RangeOfInteger { upper, .. } => Some(*upper),
                IppValue::Integer(n) => Some(*n),
                _ => None,
            })
            .unwrap_or(1)
            .clamp(1, 999);

        let ops: Vec<i32> = msg
            .find_attr(TAG_PRINTER_ATTRIBUTES, "operations-supported")
            .map(|a| a.values.iter().filter_map(IppValue::as_i32).collect())
            .unwrap_or_default();
        let supports_create_job = ops.contains(&i32::from(OP_CREATE_JOB))
            && ops.contains(&i32::from(OP_SEND_DOCUMENT));

        let marker_names = all_strs(msg, TAG_PRINTER_ATTRIBUTES, "marker-names");
        let marker_levels: Vec<i32> = msg
            .find_attr(TAG_PRINTER_ATTRIBUTES, "marker-levels")
            .map(|a| a.values.iter().filter_map(IppValue::as_i32).collect())
            .unwrap_or_default();
        let markers = marker_names
            .into_iter()
            .zip(marker_levels)
            .map(|(name, level)| MarkerInfo { name, level })
            .collect();

        Ok(Self {
            name,
            make_and_model,
            uuid,
            state,
            state_reasons,
            document_formats,
            urf_supported,
            pwg_resolutions,
            resolutions,
            media_sizes,
            default_media,
            color_modes,
            default_color,
            duplex_modes,
            default_duplex,
            max_copies,
            supports_create_job,
            markers,
        })
    }
}

fn base_op_group(printer_uri: &str) -> AttributeGroup {
    AttributeGroup {
        tag: TAG_OPERATION_ATTRIBUTES,
        attributes: vec![
            IppAttribute {
                name: "attributes-charset".into(),
                values: vec![IppValue::Charset("utf-8".into())],
            },
            IppAttribute {
                name: "attributes-natural-language".into(),
                values: vec![IppValue::NaturalLanguage("en".into())],
            },
            IppAttribute {
                name: "printer-uri".into(),
                values: vec![IppValue::Uri(printer_uri.to_string())],
            },
        ],
    }
}

fn job_template_group(ticket: &JobTicket) -> AttributeGroup {
    let mut attrs = vec![
        IppAttribute {
            name: "copies".into(),
            values: vec![IppValue::Integer(ticket.copies.clamp(1, 999))],
        },
        IppAttribute {
            name: "sides".into(),
            values: vec![IppValue::Keyword(ticket.duplex.as_ipp_keyword().into())],
        },
        IppAttribute {
            name: "print-color-mode".into(),
            values: vec![IppValue::Keyword(
                ticket.color_mode.as_ipp_keyword().into(),
            )],
        },
    ];
    if let Some(media) = &ticket.media_name
        && !media.is_empty()
    {
        attrs.push(IppAttribute {
            name: "media".into(),
            values: vec![IppValue::Keyword(media.clone())],
        });
    }
    AttributeGroup {
        tag: TAG_JOB_ATTRIBUTES,
        attributes: attrs,
    }
}

pub fn build_get_printer_attributes(printer_uri: &str, request_id: u32) -> IppMessage {
    let mut op = base_op_group(printer_uri);
    op.attributes.push(IppAttribute {
        name: "requested-attributes".into(),
        values: [
            "printer-name",
            "printer-make-and-model",
            "printer-uuid",
            "printer-state",
            "printer-state-reasons",
            "document-format-supported",
            "urf-supported",
            "pwg-raster-document-resolution-supported",
            "pwg-raster-document-type-supported",
            "printer-resolution-supported",
            "media-supported",
            "media-default",
            "media-col-database",
            "media-col-default",
            "sides-supported",
            "sides-default",
            "print-color-mode-supported",
            "print-color-mode-default",
            "copies-supported",
            "operations-supported",
            "marker-names",
            "marker-levels",
        ]
        .into_iter()
        .map(|s| IppValue::Keyword(s.into()))
        .collect(),
    });
    let mut msg = IppMessage::new(IPP_VERSION_2_0, OP_GET_PRINTER_ATTRIBUTES, request_id);
    msg.groups.push(op);
    msg
}

pub fn build_validate_job(printer_uri: &str, ticket: &JobTicket, request_id: u32) -> IppMessage {
    let mut op = base_op_group(printer_uri);
    op.attributes.push(IppAttribute {
        name: "requesting-user-name".into(),
        values: vec![IppValue::Name(ticket.user_name.clone())],
    });
    op.attributes.push(IppAttribute {
        name: "job-name".into(),
        values: vec![IppValue::Name(ticket.job_name.clone())],
    });
    op.attributes.push(IppAttribute {
        name: "document-format".into(),
        values: vec![IppValue::MimeMediaType(ticket.document_format.clone())],
    });
    let mut msg = IppMessage::new(IPP_VERSION_2_0, OP_VALIDATE_JOB, request_id);
    msg.groups.push(op);
    msg.groups.push(job_template_group(ticket));
    msg
}

pub fn build_create_job(printer_uri: &str, ticket: &JobTicket, request_id: u32) -> IppMessage {
    let mut op = base_op_group(printer_uri);
    op.attributes.push(IppAttribute {
        name: "requesting-user-name".into(),
        values: vec![IppValue::Name(ticket.user_name.clone())],
    });
    op.attributes.push(IppAttribute {
        name: "job-name".into(),
        values: vec![IppValue::Name(ticket.job_name.clone())],
    });
    let mut msg = IppMessage::new(IPP_VERSION_2_0, OP_CREATE_JOB, request_id);
    msg.groups.push(op);
    msg.groups.push(job_template_group(ticket));
    msg
}

pub fn build_send_document(
    printer_uri: &str,
    job_id: i32,
    user_name: &str,
    document_format: &str,
    last_document: bool,
    request_id: u32,
) -> IppMessage {
    let mut op = base_op_group(printer_uri);
    op.attributes.push(IppAttribute {
        name: "job-id".into(),
        values: vec![IppValue::Integer(job_id)],
    });
    op.attributes.push(IppAttribute {
        name: "requesting-user-name".into(),
        values: vec![IppValue::Name(user_name.to_string())],
    });
    op.attributes.push(IppAttribute {
        name: "document-format".into(),
        values: vec![IppValue::MimeMediaType(document_format.to_string())],
    });
    op.attributes.push(IppAttribute {
        name: "last-document".into(),
        values: vec![IppValue::Boolean(last_document)],
    });
    let mut msg = IppMessage::new(IPP_VERSION_2_0, OP_SEND_DOCUMENT, request_id);
    msg.groups.push(op);
    msg
}

pub fn build_print_job(printer_uri: &str, ticket: &JobTicket, request_id: u32) -> IppMessage {
    let mut op = base_op_group(printer_uri);
    op.attributes.push(IppAttribute {
        name: "requesting-user-name".into(),
        values: vec![IppValue::Name(ticket.user_name.clone())],
    });
    op.attributes.push(IppAttribute {
        name: "job-name".into(),
        values: vec![IppValue::Name(ticket.job_name.clone())],
    });
    op.attributes.push(IppAttribute {
        name: "document-format".into(),
        values: vec![IppValue::MimeMediaType(ticket.document_format.clone())],
    });
    let mut msg = IppMessage::new(IPP_VERSION_2_0, OP_PRINT_JOB, request_id);
    msg.groups.push(op);
    msg.groups.push(job_template_group(ticket));
    msg
}

pub fn build_get_job_attributes(
    printer_uri: &str,
    job_id: i32,
    user_name: &str,
    request_id: u32,
) -> IppMessage {
    let mut op = base_op_group(printer_uri);
    op.attributes.push(IppAttribute {
        name: "job-id".into(),
        values: vec![IppValue::Integer(job_id)],
    });
    op.attributes.push(IppAttribute {
        name: "requesting-user-name".into(),
        values: vec![IppValue::Name(user_name.to_string())],
    });
    let mut msg = IppMessage::new(IPP_VERSION_2_0, OP_GET_JOB_ATTRIBUTES, request_id);
    msg.groups.push(op);
    msg
}

pub fn build_cancel_job(
    printer_uri: &str,
    job_id: i32,
    user_name: &str,
    request_id: u32,
) -> IppMessage {
    let mut op = base_op_group(printer_uri);
    op.attributes.push(IppAttribute {
        name: "job-id".into(),
        values: vec![IppValue::Integer(job_id)],
    });
    op.attributes.push(IppAttribute {
        name: "requesting-user-name".into(),
        values: vec![IppValue::Name(user_name.to_string())],
    });
    let mut msg = IppMessage::new(IPP_VERSION_2_0, OP_CANCEL_JOB, request_id);
    msg.groups.push(op);
    msg
}

pub fn parse_job_status(msg: &IppMessage) -> Result<JobStatus, String> {
    if !msg.is_ok() {
        return Err(format!("IPP job operation failed: 0x{:04x}", msg.code));
    }
    let job_id = msg
        .find_attr(TAG_JOB_ATTRIBUTES, "job-id")
        .and_then(|a| a.values.first())
        .and_then(IppValue::as_i32)
        .ok_or_else(|| "missing job-id in IPP response".to_string())?;
    let state = msg
        .find_attr(TAG_JOB_ATTRIBUTES, "job-state")
        .and_then(|a| a.values.first())
        .and_then(IppValue::as_i32)
        .unwrap_or(3);
    let state_reasons = all_strs(msg, TAG_JOB_ATTRIBUTES, "job-state-reasons");
    let impressions_completed = msg
        .find_attr(TAG_JOB_ATTRIBUTES, "job-impressions-completed")
        .and_then(|a| a.values.first())
        .and_then(IppValue::as_i32)
        .unwrap_or(0);
    Ok(JobStatus {
        job_id,
        state,
        state_reasons,
        impressions_completed,
    })
}
