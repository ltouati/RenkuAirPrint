// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use crate::ipc::DiscoveredPrinter;
use crate::log::log_info;
use renku_mdns::cache::ResolvedService;
use renku_mdns::client::{MdnsClient, browse_direct};
use renku_mdns::wire::{SERVICE_IPP, SERVICE_IPPS, is_lan_ipv4, sanitize_display_name};
use std::time::Duration;

fn split_csv(val: Option<&str>) -> Vec<String> {
    val.unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn txt_bool(val: Option<&str>) -> bool {
    matches!(
        val.map(str::trim).map(str::to_ascii_uppercase).as_deref(),
        Some("T" | "TRUE" | "1" | "YES")
    )
}

pub fn resolved_to_printer(svc: &ResolvedService) -> Option<DiscoveredPrinter> {
    let ip = svc.ip?;
    if !is_lan_ipv4(ip) {
        return None;
    }
    let use_tls = if svc.service_type.contains("_ipps") {
        true
    } else if svc.service_type.contains("_ipp") {
        false
    } else {
        return None;
    };

    let raw_label = svc.instance_name.split('.').next().unwrap_or("AirPrint Printer");
    let name = sanitize_display_name(raw_label);
    let name = if name.is_empty() {
        "AirPrint Printer".into()
    } else {
        name
    };
    let get = |k: &str| svc.txt.get(k).and_then(|v| v.as_deref());
    let model = get("ty")
        .map(sanitize_display_name)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| name.clone());
    let rp_raw = get("rp").unwrap_or("ipp/print").trim();
    let resource_path = if rp_raw.starts_with('/') {
        rp_raw.to_string()
    } else {
        format!("/{rp_raw}")
    };
    let port = if svc.port != 0 {
        svc.port
    } else if use_tls {
        443
    } else {
        631
    };

    Some(DiscoveredPrinter {
        name,
        model,
        instance_name: svc.instance_name.clone(),
        hostname: svc.hostname.clone(),
        ip,
        port,
        resource_path,
        use_tls,
        uuid: get("uuid").map(ToString::to_string),
        pdl: split_csv(get("pdl")),
        urf: split_csv(get("urf")),
        color: txt_bool(get("color")),
        duplex: txt_bool(get("duplex")),
        note: get("note").map(sanitize_display_name).filter(|s| !s.is_empty()),
    })
}

/// Deduplicates discovered printers sharing the same UUID (or IP + resource_path),
/// preferring `_ipps._tcp` (TLS) over plain `_ipp._tcp`.
pub fn deduplicate_printers(printers: Vec<DiscoveredPrinter>) -> Vec<DiscoveredPrinter> {
    let mut out: Vec<DiscoveredPrinter> = Vec::with_capacity(printers.len());
    for p in printers {
        let same = |a: &DiscoveredPrinter, b: &DiscoveredPrinter| -> bool {
            if let (Some(u1), Some(u2)) = (&a.uuid, &b.uuid)
                && !u1.is_empty()
                && !u2.is_empty()
            {
                return u1.eq_ignore_ascii_case(u2);
            }
            a.ip == b.ip && a.resource_path.eq_ignore_ascii_case(&b.resource_path)
        };
        if let Some(existing) = out.iter_mut().find(|e| same(e, &p)) {
            if !existing.use_tls && p.use_tls {
                *existing = p;
            }
        } else {
            out.push(p);
        }
    }
    out.sort_by_key(|p| p.name.to_lowercase());
    out
}

pub fn discover_airprint_printers(budget: Duration) -> Vec<DiscoveredPrinter> {
    let clamped = budget.clamp(Duration::from_millis(80), Duration::from_millis(2500));
    let client = MdnsClient::default();
    let (via_daemon, resolved) = if client.ping().is_ok() {
        let half = (clamped / 2).max(Duration::from_millis(40));
        let mut all = Vec::new();
        for svc in [SERVICE_IPPS, SERVICE_IPP] {
            if let Ok(mut list) = client.browse(svc, half) {
                all.append(&mut list);
            }
        }
        (true, all)
    } else {
        (false, browse_direct(&[SERVICE_IPPS, SERVICE_IPP], clamped))
    };
    let printers: Vec<DiscoveredPrinter> = resolved.iter().filter_map(resolved_to_printer).collect();
    let dedup = deduplicate_printers(printers);
    log_info(
        "discovery",
        &format!(
            "discovered {} AirPrint printer(s) via {}",
            dedup.len(),
            if via_daemon { "renku-mdnsd" } else { "direct UDP mDNS" }
        ),
    );
    for p in &dedup {
        log_info(
            "discovery",
            &format!(
                "  printer '{}' ({}) at {}:{} tls={} path={}",
                p.name, p.model, p.ip, p.port, p.use_tls, p.resource_path
            ),
        );
    }
    dedup
}
