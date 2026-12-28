// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use renku_ipp::model::{
    ColorMode, DuplexMode, JobTicket, PrinterCapabilities, build_cancel_job, build_create_job,
    build_get_printer_attributes, build_print_job, build_send_document, parse_job_status,
};
use renku_ipp::wire::{
    AttributeGroup, IPP_VERSION_2_0, IppAttribute, IppMessage, IppValue, OP_CREATE_JOB,
    OP_GET_PRINTER_ATTRIBUTES, OP_PRINT_JOB, OP_SEND_DOCUMENT, STATUS_OK, TAG_JOB_ATTRIBUTES,
    TAG_OPERATION_ATTRIBUTES, TAG_PRINTER_ATTRIBUTES,
};

#[test]
fn round_trips_ipp_2_0_collections_sets_resolutions_and_ranges() {
    let mut msg = IppMessage::new(IPP_VERSION_2_0, STATUS_OK, 42);
    msg.groups.push(AttributeGroup {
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
        ],
    });
    msg.groups.push(AttributeGroup {
        tag: TAG_PRINTER_ATTRIBUTES,
        attributes: vec![
            IppAttribute {
                name: "printer-name".into(),
                values: vec![IppValue::Name("Office AirPrint".into())],
            },
            IppAttribute {
                name: "printer-make-and-model".into(),
                values: vec![IppValue::Text("HP OfficeJet Pro 9010".into())],
            },
            IppAttribute {
                name: "printer-state".into(),
                values: vec![IppValue::Enum(3)],
            },
            IppAttribute {
                name: "document-format-supported".into(),
                values: vec![
                    IppValue::MimeMediaType("application/pdf".into()),
                    IppValue::MimeMediaType("image/urf".into()),
                    IppValue::MimeMediaType("image/pwg-raster".into()),
                ],
            },
            IppAttribute {
                name: "printer-resolution-supported".into(),
                values: vec![
                    IppValue::Resolution {
                        x: 300,
                        y: 300,
                        units: 3,
                    },
                    IppValue::Resolution {
                        x: 600,
                        y: 600,
                        units: 3,
                    },
                ],
            },
            IppAttribute {
                name: "copies-supported".into(),
                values: vec![IppValue::RangeOfInteger {
                    lower: 1,
                    upper: 99,
                }],
            },
            IppAttribute {
                name: "sides-supported".into(),
                values: vec![
                    IppValue::Keyword("one-sided".into()),
                    IppValue::Keyword("two-sided-long-edge".into()),
                ],
            },
            IppAttribute {
                name: "print-color-mode-supported".into(),
                values: vec![
                    IppValue::Keyword("monochrome".into()),
                    IppValue::Keyword("color".into()),
                ],
            },
            IppAttribute {
                name: "operations-supported".into(),
                values: vec![
                    IppValue::Enum(i32::from(OP_PRINT_JOB)),
                    IppValue::Enum(i32::from(OP_CREATE_JOB)),
                    IppValue::Enum(i32::from(OP_SEND_DOCUMENT)),
                ],
            },
            IppAttribute {
                name: "media-col-database".into(),
                values: vec![IppValue::Collection(vec![
                    IppAttribute {
                        name: "media-size".into(),
                        values: vec![IppValue::Collection(vec![
                            IppAttribute {
                                name: "x-dimension".into(),
                                values: vec![IppValue::Integer(21000)],
                            },
                            IppAttribute {
                                name: "y-dimension".into(),
                                values: vec![IppValue::Integer(29700)],
                            },
                        ])],
                    },
                    IppAttribute {
                        name: "media-left-margin".into(),
                        values: vec![IppValue::Integer(423)],
                    },
                    IppAttribute {
                        name: "media-right-margin".into(),
                        values: vec![IppValue::Integer(423)],
                    },
                    IppAttribute {
                        name: "media-top-margin".into(),
                        values: vec![IppValue::Integer(423)],
                    },
                    IppAttribute {
                        name: "media-bottom-margin".into(),
                        values: vec![IppValue::Integer(423)],
                    },
                ])],
            },
            IppAttribute {
                name: "marker-names".into(),
                values: vec![
                    IppValue::Name("Black".into()),
                    IppValue::Name("Cyan".into()),
                ],
            },
            IppAttribute {
                name: "marker-levels".into(),
                values: vec![IppValue::Integer(82), IppValue::Integer(45)],
            },
        ],
    });

    let encoded = msg.encode().expect("encode IPP message");
    let (decoded, consumed) = IppMessage::decode(&encoded).expect("decode IPP message");
    assert_eq!(consumed, encoded.len());
    assert_eq!(decoded, msg);

    let caps = PrinterCapabilities::from_ipp(&decoded).expect("extract capabilities");
    assert_eq!(caps.name, "Office AirPrint");
    assert_eq!(caps.make_and_model, "HP OfficeJet Pro 9010");
    assert_eq!(caps.max_copies, 99);
    assert!(caps.supports_create_job);
    assert!(caps.document_formats.contains(&"image/urf".to_string()));
    assert_eq!(caps.resolutions.len(), 2);
    assert_eq!(caps.media_sizes.len(), 1);
    assert_eq!(caps.media_sizes[0].width_hundredths_mm, 21000);
    assert_eq!(caps.media_sizes[0].height_hundredths_mm, 29700);
    assert_eq!(caps.media_sizes[0].margin_left_hundredths_mm, 423);
    assert!(caps.color_modes.contains(&ColorMode::Color));
    assert!(caps.duplex_modes.contains(&DuplexMode::TwoSidedLongEdge));
    assert_eq!(caps.markers.len(), 2);
    assert_eq!(caps.markers[0].level, 82);
}

#[test]
fn rejects_malformed_ipp_and_deeply_nested_collections() {
    // Too short
    assert!(IppMessage::decode(&[0x02, 0x00, 0x00]).is_err());

    // Missing end-of-attributes tag
    let mut no_end = vec![0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01];
    assert!(IppMessage::decode(&no_end).is_err());

    // Excessively nested collections (> MAX_COLLECTION_DEPTH)
    no_end.clear();
    no_end.extend_from_slice(&[0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x04]);
    // Outer attr "x" = begCollection
    no_end.push(0x34);
    no_end.extend_from_slice(&1u16.to_be_bytes());
    no_end.push(b'x');
    no_end.extend_from_slice(&0u16.to_be_bytes());
    for _ in 0..12 {
        no_end.push(0x4A); // memberAttrName
        no_end.extend_from_slice(&0u16.to_be_bytes());
        no_end.extend_from_slice(&1u16.to_be_bytes());
        no_end.push(b'm');
        no_end.push(0x34); // begCollection
        no_end.extend_from_slice(&0u16.to_be_bytes());
        no_end.extend_from_slice(&0u16.to_be_bytes());
    }
    no_end.push(0x03);
    assert!(IppMessage::decode(&no_end).is_err());

    // Stray endCollection outside begCollection must be rejected
    let stray_end = vec![
        0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x04, 0x37, 0x00, 0x00, 0x00, 0x00, 0x03,
    ];
    assert!(IppMessage::decode(&stray_end).is_err());

    // Delimiter tag inside collection (e.g., 0x03 end-of-attributes) must be rejected
    let delim_in_col = vec![
        0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x04, 0x34, 0x00, 0x01, b'x', 0x00, 0x00,
        0x03,
    ];
    assert!(IppMessage::decode(&delim_in_col).is_err());

    // Excessive attribute groups (> MAX_GROUPS) must be rejected
    let mut many_groups = vec![0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01];
    many_groups.extend(std::iter::repeat_n(0x04u8, 80));
    many_groups.push(0x03);
    assert!(IppMessage::decode(&many_groups).is_err());
}

#[test]
fn builds_standard_ipp_operation_requests_and_parses_job_status() {
    let uri = "ipps://printer.local:631/ipp/print";
    let req = build_get_printer_attributes(uri, 7);
    assert_eq!(req.code, OP_GET_PRINTER_ATTRIBUTES);
    assert_eq!(req.request_id, 7);
    let op_attrs = &req.groups[0].attributes;
    assert_eq!(op_attrs[0].name, "attributes-charset");
    assert_eq!(op_attrs[1].name, "attributes-natural-language");
    assert_eq!(op_attrs[2].name, "printer-uri");

    let ticket = JobTicket {
        job_name: "Invoice.pdf".into(),
        user_name: "ltouati".into(),
        document_format: "image/urf".into(),
        copies: 2,
        color_mode: ColorMode::Color,
        duplex: DuplexMode::TwoSidedLongEdge,
        media_name: Some("iso_a4_210x297mm".into()),
        dpi: 300,
    };
    let cj = build_create_job(uri, &ticket, 8);
    assert_eq!(cj.code, OP_CREATE_JOB);
    assert!(cj.find_attr(TAG_JOB_ATTRIBUTES, "copies").is_some());
    assert!(cj.find_attr(TAG_JOB_ATTRIBUTES, "sides").is_some());

    let sd = build_send_document(uri, 101, "ltouati", "image/urf", true, 9);
    assert_eq!(sd.code, OP_SEND_DOCUMENT);
    assert!(sd.find_attr(TAG_OPERATION_ATTRIBUTES, "last-document").is_some());

    let pj = build_print_job(uri, &ticket, 10);
    assert_eq!(pj.code, OP_PRINT_JOB);

    let cancel = build_cancel_job(uri, 101, "ltouati", 11);
    assert!(cancel.find_attr(TAG_OPERATION_ATTRIBUTES, "job-id").is_some());

    let mut job_resp = IppMessage::new(IPP_VERSION_2_0, STATUS_OK, 9);
    job_resp.groups.push(AttributeGroup {
        tag: TAG_JOB_ATTRIBUTES,
        attributes: vec![
            IppAttribute {
                name: "job-id".into(),
                values: vec![IppValue::Integer(101)],
            },
            IppAttribute {
                name: "job-state".into(),
                values: vec![IppValue::Enum(9)], // completed
            },
            IppAttribute {
                name: "job-state-reasons".into(),
                values: vec![IppValue::Keyword("job-completed-successfully".into())],
            },
            IppAttribute {
                name: "job-impressions-completed".into(),
                values: vec![IppValue::Integer(3)],
            },
        ],
    });
    let st = parse_job_status(&job_resp).expect("parse job status");
    assert_eq!(st.job_id, 101);
    assert_eq!(st.state, 9);
    assert_eq!(st.impressions_completed, 3);
}
