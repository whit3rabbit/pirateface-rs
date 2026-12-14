//! Human sizes and rates: budgets like "200G", decimal MB/s rates, and display helpers.

/// Decimal MB/s as bytes per second, refusing what an engine would silently clamp to unlimited.
pub fn parse_rate_mbps(value: &str) -> Result<u32, String> {
    let bps = value
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| (v * 1_000_000.0) as i128);
    match bps {
        Some(b) if (1..=i32::MAX as i128).contains(&b) => Ok(b as u32),
        _ => Err(format!(
            "use a rate between 1 byte/s and 2147 MB/s (decimal MB/s, e.g. 5; got {value:?})"
        )),
    }
}

/// A binary size like 200G, 1.5T, 10GiB or a bare byte count; at least 1 byte.
pub fn parse_budget(value: &str) -> Result<u64, String> {
    let v = value.trim();
    let err = || {
        format!(
            "use a size like 200G or 1.5T (binary units), or a whole number of bytes; got {value:?}"
        )
    };
    let upper = v.to_ascii_uppercase();
    let body = upper
        .strip_suffix("IB")
        .or_else(|| upper.strip_suffix('B'))
        .unwrap_or(&upper);
    let (num, shift) = match body.chars().last() {
        Some(c @ ('K' | 'M' | 'G' | 'T' | 'P')) => {
            let shift = 10 * (1 + "KMGTP".find(c).unwrap_or(0) as u32);
            (&body[..body.len() - 1], shift)
        }
        _ => (body, 0),
    };
    // Python allows spaces or tabs between the number and its unit ("200 G").
    let num = num.trim_end_matches([' ', '\t']);
    if num.is_empty()
        || !num.chars().all(|c| c.is_ascii_digit() || c == '.')
        || num.matches('.').count() > 1
    {
        return Err(err());
    }
    if shift == 0 && num.contains('.') {
        return Err(err());
    }
    let bytes = num.parse::<f64>().map_err(|_| err())? * (1u64 << shift) as f64;
    if !bytes.is_finite() || bytes < 1.0 || bytes > u64::MAX as f64 {
        return Err(err());
    }
    Ok(bytes as u64)
}

/// "1.23 GB" style decimal display used in status lines.
pub fn human(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.2} GB", b / 1e9)
    } else if b >= 1e5 {
        format!("{:.1} MB", b / 1e6)
    } else {
        format!("{:.1} kB", b / 1e3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates() {
        assert_eq!(parse_rate_mbps("5"), Ok(5_000_000));
        assert_eq!(parse_rate_mbps("0.000001"), Ok(1));
        assert!(parse_rate_mbps("0").is_err());
        assert!(parse_rate_mbps("3000").is_err());
        assert!(parse_rate_mbps("nan").is_err());
    }

    #[test]
    fn budgets() {
        assert_eq!(parse_budget("200G"), Ok(200 << 30));
        assert_eq!(parse_budget("1.5T"), Ok(3 << 39));
        assert_eq!(parse_budget("10GiB"), Ok(10 << 30));
        assert_eq!(parse_budget("1024"), Ok(1024));
        assert_eq!(parse_budget("200 G"), Ok(200 << 30));
        assert_eq!(parse_budget("1.5\tTiB"), Ok(3 << 39));
        for bad in [
            "", "0", "1.5", "G", " G", "-1G", "1..2G", "12X", "2 0G", "200G B",
        ] {
            assert!(parse_budget(bad).is_err(), "{bad}");
        }
    }
}
