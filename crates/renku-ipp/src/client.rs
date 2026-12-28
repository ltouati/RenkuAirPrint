// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::http::{IppEndpoint, post_ipp_buffered, post_ipp_chunked};
use crate::model::{
    JobStatus, JobTicket, PrinterCapabilities, build_cancel_job, build_create_job,
    build_get_job_attributes, build_get_printer_attributes, build_print_job, build_send_document,
    parse_job_status,
};
use crate::wire::IppMessage;
use std::io::Read;
use std::sync::atomic::{AtomicU32, Ordering};

pub struct IppClient {
    pub endpoint: IppEndpoint,
    pub printer_uri: String,
    next_id: AtomicU32,
}

impl IppClient {
    pub fn new(endpoint: IppEndpoint, printer_uri: String) -> Self {
        Self {
            endpoint,
            printer_uri,
            next_id: AtomicU32::new(1),
        }
    }

    fn next_request_id(&self) -> u32 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn decode_matching_response(&self, req_id: u32, body: &[u8]) -> Result<IppMessage, String> {
        let (msg, _) = IppMessage::decode(body)?;
        if msg.request_id != req_id {
            return Err(format!(
                "IPP request-id mismatch: expected {req_id}, got {}",
                msg.request_id
            ));
        }
        Ok(msg)
    }

    pub fn get_printer_attributes(&self) -> Result<(PrinterCapabilities, Option<String>), String> {
        let req_id = self.next_request_id();
        let req = build_get_printer_attributes(&self.printer_uri, req_id);
        let encoded = req.encode()?;
        let resp = post_ipp_buffered(&self.endpoint, &encoded, &[])?;
        if resp.status_code != 200 {
            return Err(format!("HTTP error {} from printer", resp.status_code));
        }
        let msg = self.decode_matching_response(req_id, &resp.body)?;
        let caps = PrinterCapabilities::from_ipp(&msg)?;
        Ok((caps, resp.peer_cert_sha256))
    }

    pub fn create_job(&self, ticket: &JobTicket) -> Result<i32, String> {
        let req_id = self.next_request_id();
        let req = build_create_job(&self.printer_uri, ticket, req_id);
        let encoded = req.encode()?;
        let resp = post_ipp_buffered(&self.endpoint, &encoded, &[])?;
        if resp.status_code != 200 {
            return Err(format!("Create-Job HTTP error {}", resp.status_code));
        }
        let msg = self.decode_matching_response(req_id, &resp.body)?;
        let st = parse_job_status(&msg)?;
        Ok(st.job_id)
    }

    pub fn send_document_stream<R: Read>(
        &self,
        job_id: i32,
        user_name: &str,
        document_format: &str,
        reader: &mut R,
    ) -> Result<JobStatus, String> {
        let req_id = self.next_request_id();
        let req = build_send_document(
            &self.printer_uri,
            job_id,
            user_name,
            document_format,
            true,
            req_id,
        );
        let encoded = req.encode()?;
        let resp = post_ipp_chunked(&self.endpoint, &encoded, reader)?;
        if resp.status_code != 200 {
            return Err(format!("Send-Document HTTP error {}", resp.status_code));
        }
        let msg = self.decode_matching_response(req_id, &resp.body)?;
        parse_job_status(&msg)
    }

    pub fn print_job_stream<R: Read>(
        &self,
        ticket: &JobTicket,
        reader: &mut R,
    ) -> Result<JobStatus, String> {
        let req_id = self.next_request_id();
        let req = build_print_job(&self.printer_uri, ticket, req_id);
        let encoded = req.encode()?;
        let resp = post_ipp_chunked(&self.endpoint, &encoded, reader)?;
        if resp.status_code != 200 {
            return Err(format!("Print-Job HTTP error {}", resp.status_code));
        }
        let msg = self.decode_matching_response(req_id, &resp.body)?;
        parse_job_status(&msg)
    }

    pub fn get_job_attributes(&self, job_id: i32, user_name: &str) -> Result<JobStatus, String> {
        let req_id = self.next_request_id();
        let req = build_get_job_attributes(&self.printer_uri, job_id, user_name, req_id);
        let encoded = req.encode()?;
        let resp = post_ipp_buffered(&self.endpoint, &encoded, &[])?;
        if resp.status_code != 200 {
            return Err(format!("Get-Job-Attributes HTTP error {}", resp.status_code));
        }
        let msg = self.decode_matching_response(req_id, &resp.body)?;
        parse_job_status(&msg)
    }

    pub fn cancel_job(&self, job_id: i32, user_name: &str) -> Result<(), String> {
        let req_id = self.next_request_id();
        let req = build_cancel_job(&self.printer_uri, job_id, user_name, req_id);
        let encoded = req.encode()?;
        let resp = post_ipp_buffered(&self.endpoint, &encoded, &[])?;
        if resp.status_code != 200 {
            return Err(format!("Cancel-Job HTTP error {}", resp.status_code));
        }
        let msg = self.decode_matching_response(req_id, &resp.body)?;
        if !msg.is_ok() {
            return Err(format!("Cancel-Job IPP error: 0x{:04x}", msg.code));
        }
        Ok(())
    }
}
