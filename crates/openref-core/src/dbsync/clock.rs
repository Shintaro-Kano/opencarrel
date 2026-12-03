//! hybrid logical clock。16 桁の 16 進 = 上位 48 bit が UNIX ミリ秒・下位 16 bit が数え（字の比較 = 時計の比較）

/// 同期が一度も時計を付けていない値の時計（どの実際の編集にも負ける）
pub const MIN: &str = "0000000000000001";
/// これより先の時計の行は保留する（ミリ秒）
pub const FUTURE_MS: i64 = 5 * 60 * 1000;

pub fn encode(v: u64) -> String {
    format!("{v:016x}")
}

pub fn decode(s: &str) -> Option<u64> {
    if s.len() != 16 || !s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    u64::from_str_radix(s, 16).ok()
}

pub fn from_ms(ms: i64) -> u64 {
    (ms.max(0) as u64) << 16
}

pub fn ms_of(s: &str) -> i64 {
    decode(s).map(|v| (v >> 16) as i64).unwrap_or(0)
}

/// 次の時計 = max(壁時計, 最後 + 1)
pub fn tick(last: &str, now_ms: i64) -> String {
    let l = decode(last).unwrap_or(0);
    encode(from_ms(now_ms).max(l + 1))
}

/// 2 つの時計の大きい方
pub fn max<'a>(a: &'a str, b: &'a str) -> &'a str {
    if a >= b {
        a
    } else {
        b
    }
}

/// 時計 + 1
pub fn succ(s: &str) -> String {
    encode(decode(s).unwrap_or(0) + 1)
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// ミリ秒 → `YYYY-MM-DDTHH:MM:SS.fffZ`
pub fn iso(ms: i64) -> String {
    let t = time::OffsetDateTime::from_unix_timestamp_nanos(ms as i128 * 1_000_000).unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        t.year(),
        t.month() as u8,
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.millisecond()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn order_is_string_order() {
        let a = encode(from_ms(1000));
        let b = tick(&a, 900);
        assert!(b > a);
        assert!(MIN < a.as_str());
        assert_eq!(decode(&a), Some(1000 << 16));
        assert_eq!(ms_of(&a), 1000);
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
    }
}
