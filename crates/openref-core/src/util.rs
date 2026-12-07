//! core の中の 2 か所以上が同じ契約で使う小さな関数。葉のモジュール = core の他のモジュールを使わない（std と外の crate だけ）

use sha2::{Digest, Sha256};
use std::io;
use std::path::Path;

/// `st_flags` の SF_DATALESS（sys/stat.h）= 中身が手元に無い（クラウドの File Provider が持つ）
pub const SF_DATALESS: u32 = 0x4000_0000;

/// st_flags の値が未ダウンロードを示すか
pub fn flags_dataless(flags: u32) -> bool {
    flags & SF_DATALESS != 0
}

/// 未ダウンロードか（stat の値から = 読まない・open すると取り寄せが走る）。macOS 以外は常に false
pub fn dataless(m: &std::fs::Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        flags_dataless(m.st_flags())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = m;
        false
    }
}

/// 原子的な「無ければ rename」= macOS の `renamex_np(RENAME_EXCL)`（to が既にあれば上書きせず AlreadyExists）。
/// macOS 以外は ENOTSUP（非対応）。失敗の後にどう進むかは呼び手が決める
pub fn renamex_excl(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let f = std::ffi::CString::new(from.as_os_str().as_bytes())?;
        let t = std::ffi::CString::new(to.as_os_str().as_bytes())?;
        // SAFETY: どちらも NUL 終端の C 文字列で、呼び出しの間生きている
        if unsafe { libc::renamex_np(f.as_ptr(), t.as_ptr(), libc::RENAME_EXCL) } == 0 {
            return Ok(());
        }
        Err(io::Error::last_os_error())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (from, to);
        Err(io::Error::from_raw_os_error(libc::ENOTSUP))
    }
}

/// sha256 の 16 進（小文字 64 桁）。保存済みのファイル名・id・指紋に使われている = 出力の形を変えない
pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// 乱数 16 バイトの 16 進（小文字 32 桁・/dev/urandom・読めなければ fastrand）
pub fn random_hex() -> String {
    let mut b = [0u8; 16];
    let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| io::Read::read_exact(&mut f, &mut b)).is_ok();
    if !ok {
        b = fastrand::u128(..).to_le_bytes();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 葉のモジュール: 本番部（最初の `#[cfg(test)]` より前）に core の他のモジュールへの参照（`crate::` / `super::`）が無い（コメントも含めて）
    #[test]
    fn leaf_module_uses_no_crate_paths() {
        let code = include_str!("util.rs").split("#[cfg(test)]").next().unwrap();
        assert!(!code.contains("crate::"), "util.rs の本番部に crate:: がある");
        assert!(!code.contains("super::"), "util.rs の本番部に super:: がある");
    }

    /// 印の判定は SF_DATALESS の 1 ビット。実測の値: 未ダウンロード 0x40000060・揃った後 0x40
    #[test]
    fn dataless_is_the_one_flag_bit() {
        assert_eq!(SF_DATALESS, 0x4000_0000);
        assert!(flags_dataless(0x4000_0060));
        assert!(!flags_dataless(0x40));
        assert!(!flags_dataless(0));
    }

    /// 行き先が無ければ移る・あれば AlreadyExists で何も動かない（元が残り、行き先は上書きされない）
    #[cfg(target_os = "macos")]
    #[test]
    fn renamex_excl_moves_only_to_a_free_name() {
        let dir = std::env::temp_dir().join(format!("openref-util-excl-{}-{:x}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("a.tmp"), dir.join("a.pdf"));
        std::fs::write(&from, b"x").unwrap();
        renamex_excl(&from, &to).unwrap();
        assert!(!from.exists());
        assert_eq!(std::fs::read(&to).unwrap(), b"x");
        std::fs::write(&from, b"y").unwrap();
        let e = renamex_excl(&from, &to).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&from).unwrap(), b"y");
        assert_eq!(std::fs::read(&to).unwrap(), b"x");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 既知の値（FIPS 180-2 の "abc"）と、1 バイトずつ `{:02x}` に並べた形と同じ字
    #[test]
    fn sha256_hex_known_value_and_form() {
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let big = vec![0u8; 1 << 20];
        for b in [&b""[..], b"abc", "日本語".as_bytes(), &big] {
            let bytewise: String = Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect();
            assert_eq!(sha256_hex(b), bytewise);
        }
    }

    /// 小文字 16 進の 32 桁・2 回が違う
    #[test]
    fn random_hex_is_32_lower_hex_and_fresh() {
        let (a, b) = (random_hex(), random_hex());
        for v in [&a, &b] {
            assert_eq!(v.len(), 32, "{v}");
            assert!(v.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()), "{v}");
        }
        assert_ne!(a, b);
    }
}
