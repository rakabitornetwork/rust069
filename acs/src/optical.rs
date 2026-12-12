//! Konversi nilai daya optik (RXPower/TXPower) dari CPE menjadi dBm.
//!
//! Satuan di TR-069 tidak seragam antar vendor. Terbukti dari data lapangan (ZTE F477V2,
//! Huawei, ZICG lewat jalur X_CU_/X_CMCC_/X_CT-COM_): bilangan bulat positif adalah satuan
//! **0,1 µW** (TX ≈ 14000–18000 → +1,5…+2,6 dBm; RX ≈ 14–345 → −28…−14 dBm).
//! Vendor lain dapat melaporkan dBm langsung (mis. `-22.5`) atau dBm×100 (mis. `-2250`).
//! Fungsi ini menebak berdasarkan bentuk nilai, dan hasilnya selalu dicek kewajarannya
//! (−50…+15 dBm); di luar itu dikembalikan `None` agar UI menampilkan nilai mentah saja.

/// Satuan yang dipakai untuk mengonversi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    /// Bilangan bulat positif dalam 0,1 µW.
    TenthMicroWatt,
    /// Sudah dBm (mis. `-22.5` atau `-22`).
    Dbm,
    /// dBm × 100 (mis. `-2250`).
    DbmX100,
}

impl Basis {
    pub fn label(self) -> &'static str {
        match self {
            Basis::TenthMicroWatt => "0,1 µW",
            Basis::Dbm => "dBm",
            Basis::DbmX100 => "dBm×100",
        }
    }
}

const MIN_DBM: f64 = -50.0;
const MAX_DBM: f64 = 15.0;

/// Ubah nilai mentah menjadi (dBm, satuan asal). `None` bila kosong, nol, atau tidak masuk akal.
pub fn to_dbm(raw: &str) -> Option<(f64, Basis)> {
    let raw = raw.trim();
    let v: f64 = raw.parse().ok()?;
    if !v.is_finite() {
        return None;
    }
    let has_fraction = raw.contains('.');
    let (dbm, basis) = if has_fraction {
        (v, Basis::Dbm)
    } else if v < 0.0 {
        if v <= -500.0 {
            (v / 100.0, Basis::DbmX100)
        } else {
            (v, Basis::Dbm)
        }
    } else if v > 0.0 {
        (10.0 * (v / 10000.0).log10(), Basis::TenthMicroWatt)
    } else {
        return None; // 0 = tidak ada sinyal / belum diukur
    };
    ((MIN_DBM..=MAX_DBM).contains(&dbm)).then_some((round2(dbm), basis))
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tenth_microwatt_from_zte() {
        assert_eq!(to_dbm("33"), Some((-24.81, Basis::TenthMicroWatt)));
        assert_eq!(to_dbm("63"), Some((-22.01, Basis::TenthMicroWatt)));
        assert_eq!(to_dbm("345"), Some((-14.62, Basis::TenthMicroWatt)));
        assert_eq!(to_dbm("14"), Some((-28.54, Basis::TenthMicroWatt)));
        // TX ONU EPON: ±+2 dBm
        let (tx, b) = to_dbm("15665").unwrap();
        assert_eq!(b, Basis::TenthMicroWatt);
        assert!((tx - 1.95).abs() < 0.01);
    }

    #[test]
    fn already_dbm_or_scaled() {
        assert_eq!(to_dbm("-22.5"), Some((-22.5, Basis::Dbm)));
        assert_eq!(to_dbm("-22"), Some((-22.0, Basis::Dbm)));
        assert_eq!(to_dbm("-2250"), Some((-22.5, Basis::DbmX100)));
        assert_eq!(to_dbm(" 2.31 "), Some((2.31, Basis::Dbm)));
    }

    #[test]
    fn rejects_empty_zero_and_nonsense() {
        assert_eq!(to_dbm(""), None);
        assert_eq!(to_dbm("abc"), None);
        assert_eq!(to_dbm("0"), None);
        assert_eq!(to_dbm("NaN"), None);
        assert_eq!(to_dbm("-99999"), None); // dBm×100 = -999 dBm
        assert_eq!(to_dbm("99999999"), None); // 10^4 mW terlalu besar
    }
}
