// SPDX-License-Identifier: GPL-3.0-or-later
//! RX daemon status: `GET :8088/api/status` (C# `SdrRxClient.GetStatusAsync`,
//! `LibreSDR/SdrRxClient.cs:57-75`, and the error handling of `SdrBoardHttp.Check`,
//! `LibreSDR/SdrBoard.cs:223-244`).

use serde::Serialize;
use serde_json::Value;

/// Snapshot of `GET /api/status` (C# `SdrRxStatus`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BoardRxStatus {
    pub ts_locked: bool,
    pub net_lock: bool,
    pub frequency_mhz: f64,
    pub bandwidth_mhz: f64,
    pub rssi_db: f64,
    pub gain_db: f64,
    pub ts_mbps: f64,
    /// QPSK Es/N0 estimate in dB; -99 when out of range or not locked.
    pub snr_est_db: f64,
    pub ok_packets: i64,
    pub bad_packets: i64,
    pub fec_rate: String,
    pub gain_mode: String,
    pub error: String,
}

/// C# `SdrBoardHttp.Bool`: only a JSON `true` is true.
fn json_bool(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Bool(true)))
}

/// C# `SdrBoardHttp.Num`: a JSON number, else the fallback.
fn json_num(v: Option<&Value>, fallback: f64) -> f64 {
    v.and_then(Value::as_f64).unwrap_or(fallback)
}

/// C# `SdrBoardHttp.Str`: a JSON string, else "".
fn json_str(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or_default().to_owned()
}

impl BoardRxStatus {
    /// Field mapping of `SdrRxClient.GetStatusAsync`.
    pub fn from_json(n: &Value) -> Self {
        Self {
            ts_locked: json_bool(n.get("ts_locked")),
            net_lock: json_bool(n.get("net_lock")),
            frequency_mhz: json_num(n.get("freq_hz"), 0.0) / 1e6,
            bandwidth_mhz: json_num(n.get("bw_hz"), 0.0) / 1e6,
            rssi_db: json_num(n.get("rssi_db"), 0.0),
            gain_db: json_num(n.get("gain_db"), 0.0),
            ts_mbps: json_num(n.get("ts_mbps"), 0.0),
            snr_est_db: json_num(n.get("snr_est_db"), -99.0),
            ok_packets: json_num(n.get("ok_pkts"), 0.0) as i64,
            bad_packets: json_num(n.get("bad_pkts"), 0.0) as i64,
            fec_rate: json_str(n.get("fec_rate")),
            gain_mode: json_str(n.get("gain_mode")),
            error: json_str(n.get("error")),
        }
    }
}

/// Status text the C# window shows when the board refuses the token (`LibreSDRForm.cs:402`).
pub const NEEDS_PAIRING: &str = "Board needs pairing: click Pair...";

/// One poll. `Err` carries the C# status-line text (`LibreSDRForm.PollDaemonAsync`, `:386-415`).
pub async fn poll(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
) -> Result<BoardRxStatus, String> {
    let mut req = client.get(url);
    if let Some(t) = token.filter(|t| !t.is_empty()) {
        req = req.bearer_auth(t);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("RX daemon not answering: {e}"))?;
    let code = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("RX daemon not answering: {e}"))?;
    let node: Option<Value> = if body.trim().is_empty() {
        None
    } else {
        serde_json::from_str(&body).ok()
    };
    if code == reqwest::StatusCode::NOT_FOUND {
        return Err(
            "RX daemon not answering: GET api/status: HTTP 404 (not in this firmware)".into(),
        );
    }
    if code == reqwest::StatusCode::UNAUTHORIZED
        || json_bool(node.as_ref().and_then(|n| n.get("auth_required")))
    {
        return Err(NEEDS_PAIRING.into());
    }
    if !code.is_success() {
        let err = json_str(node.as_ref().and_then(|n| n.get("error")));
        let detail = if err.is_empty() {
            body.chars().take(160).collect()
        } else {
            err
        };
        return Err(format!(
            "RX daemon not answering: GET api/status: HTTP {} {detail}",
            code.as_u16()
        ));
    }
    let Some(node @ Value::Object(_)) = node else {
        return Err(format!(
            "RX daemon not answering: GET api/status: not a JSON object: {}",
            body.chars().take(160).collect::<String>()
        ));
    };
    if let Some(Value::Bool(false)) = node.get("ok") {
        return Err(format!(
            "RX daemon not answering: GET api/status: {}",
            json_str(node.get("error"))
        ));
    }
    Ok(BoardRxStatus::from_json(&node))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_fields_like_the_csharp() {
        let v: Value = serde_json::from_str(
            r#"{"ts_locked":true,"net_lock":1,"freq_hz":435250000,"bw_hz":2000000,
                "rssi_db":-61.5,"gain_db":40,"ts_mbps":2.1,"ok_pkts":10,"bad_pkts":"3",
                "fec_rate":"2/3","gain_mode":"slow_attack"}"#,
        )
        .unwrap_or(Value::Null);
        let s = BoardRxStatus::from_json(&v);
        assert!(s.ts_locked);
        assert!(!s.net_lock, "only JSON true counts");
        assert!((s.frequency_mhz - 435.25).abs() < 1e-9);
        assert_eq!(s.snr_est_db, -99.0);
        assert_eq!(s.ok_packets, 10);
        assert_eq!(s.bad_packets, 0);
        assert_eq!(s.fec_rate, "2/3");
    }
}
