//! 置き場 = 利用者が選ぶ 1 つのフォルダ `OpenCarrel/`。設定すると新しい PDF の書き先になり、本棚は中の `Shelf/` の直下のフォルダを一覧に出す。
//!
//! ```text
//! OpenCarrel/
//!   Library/library.json   蔵書の印 {format, library_id, created_by, created_at}
//!   Library/All Papers/…   新しい PDF（名前 = drive_layout::library_target）
//!   Shelf/                 （空のフォルダとして作るだけ）
//!   Note/                  （同上）
//! ```
//!
//! - 設定の鍵 [`KEY_ROOT`] = この Mac の物（`OpenCarrel/` の絶対パス・NFC）。未設定なら今までと 1 バイトも変わらない
//!   （`pdf_write_mode` の managed / drive のまま）。設定があればそれが新しい PDF の書き先（`pdf_write_mode` に依らない）
//! - 置き場が見えない（クラウドが未マウントなど）→ [`Target::Unreachable`] = 呼び手は managed へ降格してその事実を見せる
//! - この Mac の ID [`KEY_DEVICE`] と蔵書の ID は乱数（ホスト名・ユーザー名・メールを使わない）
//! - `Paperpile` という名前のフォルダの中は置き場にしない（Paperpile が書くフォルダ = 動かさない・書かない）
//! - 置き場を変える口は GUI だけ（MCP / CLI は読むだけ）

use crate::{CoreError, Db, Result};
use serde::{Deserialize, Serialize};
use std::ops::Deref;
use std::path::{Component, Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

/// 置き場（`OpenCarrel/` の絶対パス）の設定の鍵。本棚（`shelf/mod.rs` = `<root>/Shelf/` の直下を一覧に出す）も読む = 名前を変えない
pub const KEY_ROOT: &str = "opencarrel_root";
/// この Mac の ID（1 度だけ作って保つ・乱数 32 桁の 16 進）
pub const KEY_DEVICE: &str = "device_id";
/// 新しく作る置き場のフォルダ名
pub const FOLDER: &str = "OpenCarrel";
/// Google Drive が共有されたフォルダのショートカットの実体を置く隠しフォルダ（`CloudStorage/<会社>-<アカウント>/` の直下）
pub const SHORTCUT_TARGETS: &str = ".shortcut-targets-by-id";
/// 蔵書の印の形式の版
pub const MARK_FORMAT: u32 = 1;
const MARK_FILE: &str = "library.json";

/// 乱数 16 バイトの 16 進（/dev/urandom・読めなければ fastrand）
fn random_hex() -> String {
    let mut b = [0u8; 16];
    let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b)).is_ok();
    if !ok {
        b = fastrand::u128(..).to_le_bytes();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// この Mac の ID。無ければ作って保存する（同じ IMMEDIATE の中で読んでから書く = 2 つのプロセスが別の ID を作らない）
pub fn device_id(db: &Db) -> Result<String> {
    if let Some(v) = db.setting(KEY_DEVICE)?.filter(|v| !v.is_empty()) {
        return Ok(v);
    }
    let tx = db.write_tx()?;
    let have: Option<String> = tx
        .query_row("SELECT value FROM settings WHERE key = ?1", [KEY_DEVICE], |r| r.get(0))
        .ok()
        .filter(|v: &String| !v.is_empty());
    let id = match have {
        Some(v) => v,
        None => {
            let v = random_hex();
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [KEY_DEVICE, &v],
            )?;
            v
        }
    };
    tx.commit()?;
    Ok(id)
}

/// 設定されている置き場（空の値は未設定）
pub fn root(db: &Db) -> Result<Option<PathBuf>> {
    Ok(db.setting(KEY_ROOT)?.filter(|v| !v.trim().is_empty()).map(PathBuf::from))
}

/// パスのどこかの区画が `Paperpile`（大小無視・NFC）
fn under_paperpile(p: &Path) -> bool {
    p.components().any(|c| {
        matches!(c, Component::Normal(s) if s.to_string_lossy().nfc().collect::<String>().eq_ignore_ascii_case("Paperpile"))
    })
}

/// 新しい PDF の書き先
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// 置き場は未設定 = 今までどおり（`pdf_write_mode`）
    Unset,
    /// `OpenCarrel/Library/` の絶対パス（見えている）
    Library(PathBuf),
    /// 置き場は設定されているが使えない。`reason` = 画面に出せる文（パスはフォルダ名まで）
    Unreachable { root: PathBuf, reason: String },
}

/// 新しい PDF の書き先を決める（書く前に毎回見る = 置き場が戻れば元の書き先に戻る）
pub fn write_target(db: &Db) -> Result<Target> {
    let Some(root) = root(db)? else {
        return Ok(Target::Unset);
    };
    Ok(target_for(&root))
}

/// 画面の文で OpenCarrel フォルダを指す語。名前がふつうの [`FOLDER`] なら「OpenCarrel フォルダ」だけ（同じ語を括弧で並べない）・
/// 違う名前のフォルダ（共有されたフォルダのショートカットの中など）のときだけ「OpenCarrel フォルダ（名前）」と添える（パスはフォルダ名まで）
pub fn folder_label(root: &Path) -> String {
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| root.display().to_string());
    if name == FOLDER {
        "OpenCarrel フォルダ".into()
    } else {
        format!("OpenCarrel フォルダ（{name}）")
    }
}

/// [`write_target`] のファイルシステムの部分（DB に触らない）
pub fn target_for(root: &Path) -> Target {
    let label = folder_label(root);
    let unreachable = |why: String| Target::Unreachable { root: root.to_path_buf(), reason: why };
    if !root.is_dir() {
        return unreachable(format!("{label}が見えないため、新しい PDF を Mac 内に保存しました"));
    }
    let canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if under_paperpile(root) || under_paperpile(&canon) {
        return unreachable(format!("{label}が Paperpile のフォルダの中にあるため、新しい PDF を Mac 内に保存しました"));
    }
    let lib = root.join("Library");
    if !lib.is_dir() {
        return unreachable(format!(
            "{label}の中に Library が見つからないため、新しい PDF を Mac 内に保存しました（このフォルダを選び直すと作り直します）"
        ));
    }
    Target::Library(lib)
}

/// 蔵書の印 `Library/library.json`
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mark {
    pub format: u32,
    pub library_id: String,
    pub created_by: String,
    pub created_at: String,
}

/// 印の状態（この Mac から見て）
#[derive(Debug, Clone, PartialEq)]
pub enum MarkState {
    /// 印が無い
    Missing,
    /// この Mac が作った印
    Mine(Mark),
    /// 別の Mac が作った印（警告 = 拒まない）
    OtherMac(Mark),
    /// 読めない・壊れた JSON（書き換えない・警告）。値 = 理由
    Broken(String),
}

impl MarkState {
    /// 画面と status 用の短い名前
    pub fn code(&self) -> &'static str {
        match self {
            MarkState::Missing => "missing",
            MarkState::Mine(_) => "mine",
            MarkState::OtherMac(_) => "other_mac",
            MarkState::Broken(_) => "broken",
        }
    }
}

/// 印を読む（落ちない）
/// 印として読む大きさの上限（形式 1 の印は 200 バイトほど）
const MARK_MAX: u64 = 64 * 1024;

pub fn read_mark(root: &Path, device: &str) -> MarkState {
    use std::io::Read;
    let p = root.join("Library").join(MARK_FILE);
    // 通常のファイルだけを、上限 + 1 バイトまで読む（FIFO・フォルダ・巨大なファイルで止まらない）
    match std::fs::metadata(&p) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return MarkState::Missing,
        Err(e) => return MarkState::Broken(format!("読めません: {e}")),
        Ok(m) if !m.is_file() => return MarkState::Broken("通常のファイルではありません".into()),
        Ok(m) if m.len() > MARK_MAX => return MarkState::Broken(format!("大きすぎます（{} バイト）", m.len())),
        Ok(_) => {}
    }
    let mut bytes = Vec::new();
    if let Err(e) = std::fs::File::open(&p).and_then(|f| f.take(MARK_MAX + 1).read_to_end(&mut bytes)) {
        return MarkState::Broken(format!("読めません: {e}"));
    }
    if bytes.len() as u64 > MARK_MAX {
        return MarkState::Broken("大きすぎます".into());
    }
    match serde_json::from_slice::<Mark>(&bytes) {
        Ok(m) if m.library_id.trim().is_empty() || m.created_by.trim().is_empty() => {
            MarkState::Broken("library_id か created_by が空です".into())
        }
        Ok(m) if m.created_by == device => MarkState::Mine(m),
        Ok(m) => MarkState::OtherMac(m),
        Err(e) => MarkState::Broken(format!("解釈できません: {e}")),
    }
}

/// 書き込みの拒み（権限が無い・読むだけのファイルシステム）か
fn refused(e: &std::io::Error) -> bool {
    matches!(e.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem)
}

/// 置き場の形を作る（`Library/All Papers`・`Shelf`・`Note`）・印が無ければ作る（あれば書き換えない）。戻り値 = 作った後の印の状態。
/// 読むだけで共有されたフォルダ（`Library/` はあるが書けない）は、足りないフォルダと印を作れなくても選べる（作れなかった物は作らない）
pub fn ensure_layout(root: &Path, device: &str) -> Result<MarkState> {
    let shared = root.join("Library").is_dir();
    for d in ["Library/All Papers", "Shelf", "Note"] {
        match std::fs::create_dir_all(root.join(d)) {
            Ok(()) => {}
            Err(e) if shared && refused(&e) => {}
            Err(e) => return Err(e.into()),
        }
    }
    match read_mark(root, device) {
        MarkState::Missing => {}
        other => return Ok(other),
    }
    let mark = Mark {
        format: MARK_FORMAT,
        library_id: random_hex(),
        created_by: device.to_string(),
        created_at: time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default(),
    };
    let lib = root.join("Library");
    let tmp = lib.join(format!(".library-{:016x}.openreftmp", fastrand::u64(..)));
    match std::fs::write(&tmp, serde_json::to_vec_pretty(&mark)?) {
        Ok(()) => {}
        Err(e) if shared && refused(&e) => {
            let _ = std::fs::remove_file(&tmp);
            return Ok(MarkState::Missing);
        }
        Err(e) => return Err(e.into()),
    }
    // 「無ければ置く」= 同時に選んだ別のプロセス・別の Mac の印を上書きしない
    match crate::drive_layout::rename_noreplace(&tmp, &lib.join(MARK_FILE)) {
        Ok(()) => Ok(MarkState::Mine(mark)),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                Ok(read_mark(root, device))
            } else {
                Err(e.into())
            }
        }
    }
}

/// 祖先の置き場として採ってよい印があるか: 印として読める（format・library_id・created_by がある = Mine / OtherMac）か、
/// 読めなくても置き場の形（`Library/All Papers/` がある）なら採る（broken の警告つき）。`{}` や関係の無い `library.json` は採らない
fn has_mark(dir: &Path) -> bool {
    match read_mark(dir, "") {
        MarkState::Mine(_) | MarkState::OtherMac(_) => true,
        MarkState::Broken(_) => dir.join("Library/All Papers").is_dir(),
        MarkState::Missing => false,
    }
}

/// 祖先を遡ってよい深さか: ホームの中ならホームの直下から下（ホームそのものと上位は採らない = `~/Library` は macOS の物）・
/// ホームの外なら `/Volumes/<ボリューム>/<フォルダ>` から下（ボリュームの最上位そのものは採らない）。それ以外の所は遡らない
fn ancestor_ok(a: &Path, home: &Path) -> bool {
    if let Ok(rel) = a.strip_prefix(home) {
        return rel.components().next().is_some();
    }
    let names: Vec<_> = a.components().filter(|c| matches!(c, Component::Normal(_))).collect();
    names.len() >= 3 && names[0].as_os_str() == "Volumes"
}

/// 選んだフォルダ → 置き場のパス: 選んだ所かその祖先（[`ancestor_ok`] の範囲）に印（[`has_mark`]）があれば、その（いちばん近い）
/// フォルダ（既にある置き場の中 = `Library/`・`All Papers/`・`Shelf/` を選んでも同じ置き場 = 中に別の置き場と印を作らない。字面の祖先と、
/// symlink を解いた祖先の両方を見る）・名前が `OpenCarrel`（大小無視）ならそのもの・それ以外はその中の `OpenCarrel/`
/// （ホームやクラウドの最上位を選んでも、その中に作る = `~/Library` と重ならない）
pub fn resolve_pick(picked: &Path, home: &Path) -> PathBuf {
    if let Some(a) = picked.ancestors().find(|a| ancestor_ok(a, home) && has_mark(a)) {
        return a.to_path_buf();
    }
    if let Ok(c) = std::fs::canonicalize(picked) {
        let ch = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
        if let Some(a) = c.ancestors().find(|a| ancestor_ok(a, &ch) && has_mark(a)) {
            return a.to_path_buf();
        }
    }
    let named = picked.file_name().is_some_and(|n| n.to_string_lossy().nfc().collect::<String>().eq_ignore_ascii_case(FOLDER));
    if named {
        picked.to_path_buf()
    } else {
        picked.join(FOLDER)
    }
}

/// 置き場を選んだ結果
#[derive(Debug, Clone)]
pub struct Chosen {
    /// 保存した置き場（canonical・NFC）
    pub root: PathBuf,
    pub mark: MarkState,
}

/// 置き場を選ぶ: [`resolve_pick`] → 無ければ作る（親は実在すること）→ Note のフォルダと同じ場所の検査（`wiki::check_root_as` =
/// クラウドの最上位・`~/Library`・隠し・app_dir と重なる所は不可・symlink は実体で）・`Paperpile` の中は不可 → 形と印 → 設定に保存。
/// `db` は DB を借りる関数（GUI = Mutex のロック）。ファイルシステムの仕事（クラウドの応答待ち）はロックの外
pub fn choose<G: Deref<Target = Db>>(db: impl Fn() -> Result<G>, picked: &Path, home: &Path) -> Result<Chosen> {
    let (device, app_dir) = {
        let db = db()?;
        (device_id(&db)?, db.app_dir())
    };
    let root = resolve_pick(picked, home);
    let bad = |why: &str| Err(CoreError::BadInput(format!("OpenCarrel フォルダに {} は使えません（{why}）", root.display())));
    if !root.is_absolute() {
        return bad("絶対パスではありません");
    }
    if under_paperpile(&root) {
        return bad("Paperpile のフォルダの中です");
    }
    let mut created = false;
    if std::fs::symlink_metadata(&root).is_err() {
        match root.parent() {
            Some(parent) if parent.is_dir() => {}
            _ => return bad("入れ物のフォルダが見つかりません"),
        }
        std::fs::create_dir(&root)?;
        created = true;
    }
    let canon = match crate::wiki::check_root_as(&root, home, app_dir.as_deref(), "OpenCarrel フォルダ") {
        Ok(c) if under_paperpile(&c) => Err(CoreError::BadInput(format!(
            "OpenCarrel フォルダに {} は使えません（Paperpile のフォルダの中です）",
            root.display()
        ))),
        other => other,
    };
    let canon = match canon {
        Ok(c) => PathBuf::from(c.to_string_lossy().nfc().collect::<String>()),
        Err(e) => {
            if created {
                let _ = std::fs::remove_dir(&root); // 作ったばかりの空のフォルダだけ
            }
            return Err(e);
        }
    };
    let mark = ensure_layout(&canon, &device)?;
    db()?.set_setting(KEY_ROOT, &canon.to_string_lossy())?;
    Ok(Chosen { root: canon, mark })
}

/// 添付を読む・開く直前の検査（DB を読まない形）: `root` = 置き場。置き場の `Library/` の中（字面か、置き場の実体の中）を指す添付は、
/// 実体（symlink を解いた先）が `Library/` の中の通常のファイルである事を確かめて、解いた先のパスを返す（共有されたフォルダの誰かが
/// 後から PDF を外のファイルへの symlink に置き換えても、外を読まない）。それ以外の添付（利用者が置いた所の PDF）はそのまま返す。
/// 比べるのは NFC に揃えたパス（APFS は NFC と NFD の綴りを同じファイルとして開く = 綴りの違いで検査を外さない）。
/// `Library` そのものが symlink なら、置く口と同じく、その実体の中を `Library/` の中とする
pub fn checked_open_path(root: Option<&Path>, path: &Path) -> Result<PathBuf> {
    let Some(root) = root else { return Ok(path.to_path_buf()) };
    let nfc = |p: &Path| PathBuf::from(p.to_string_lossy().nfc().collect::<String>());
    let lib = nfc(&root.join("Library"));
    let lib_canon = std::fs::canonicalize(&lib).ok().map(|c| nfc(&c));
    let p = nfc(path);
    let under = p.starts_with(&lib) || lib_canon.as_ref().is_some_and(|c| p.starts_with(c));
    if !under {
        return Ok(path.to_path_buf());
    }
    let outside = || CoreError::BadInput("OpenCarrel フォルダの Library フォルダの外を指す PDF は開きません（共有されたフォルダの中の別名やリンクの可能性があります）".into());
    let Some(lc) = lib_canon else {
        return Err(CoreError::NotFound("OpenCarrel フォルダの Library フォルダが見えません".into()));
    };
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(outside());
    }
    let real = match std::fs::canonicalize(path) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            return Err(CoreError::NotFound(format!("PDF が OpenCarrel フォルダにまだありません（{name}）")));
        }
        Err(e) => return Err(e.into()),
    };
    let real_n = nfc(&real);
    if !real_n.starts_with(&lc) || real_n == lc {
        return Err(outside());
    }
    if !std::fs::metadata(&real)?.is_file() {
        return Err(outside());
    }
    Ok(real)
}

/// [`checked_open_path`] の DB 版（置き場を設定から読む）
pub fn checked_open(db: &Db, path: &Path) -> Result<PathBuf> {
    checked_open_path(root(db)?.as_deref(), path)
}

/// 画面に出す形（画面の文のパスはフォルダ名まで = アカウント名を含む所は出さない）: `~/Library/CloudStorage/<会社>-<アカウント>/…` → `<会社>/…`・
/// iCloud Drive → `iCloud Drive/…`・ホームの中 → `~/…`・それ以外はそのまま
pub fn display_path(p: &Path, home: &Path) -> String {
    let s: String = p.to_string_lossy().nfc().collect();
    let h: String = home.to_string_lossy().nfc().collect();
    let h = h.trim_end_matches('/');
    let Some(rel) = s.strip_prefix(h).and_then(|r| r.strip_prefix('/')) else {
        return s;
    };
    if let Some(r) = rel.strip_prefix("Library/CloudStorage/") {
        let (prov, rest) = r.split_once('/').unwrap_or((r, ""));
        let label = provider_label(prov, &Path::new(h).join("Library/CloudStorage"));
        // 共有されたフォルダのショートカットの実体（`.shortcut-targets-by-id/<項目 ID>/<共有されたフォルダ>/…`）は項目 ID を出さない
        let rest = match rest.strip_prefix(SHORTCUT_TARGETS).and_then(|x| x.strip_prefix('/')) {
            Some(x) => x.split_once('/').map(|(_, after)| after).unwrap_or(""),
            None => rest,
        };
        return if rest.is_empty() { label } else { format!("{label}/{rest}") };
    }
    if let Some(r) = rel.strip_prefix("Library/Mobile Documents/com~apple~CloudDocs") {
        return format!("iCloud Drive{r}");
    }
    format!("~/{rel}")
}

/// `~/Library/CloudStorage/<会社>-<アカウント>` の表示名: `-` の前（会社）だけ。同じ会社のフォルダが 2 つ以上あれば、名前の順で
/// 2 つ目から ` (2)`・` (3)`（アカウント名・メールは出さない）
fn provider_label(prov: &str, cloud_storage: &Path) -> String {
    let company = |n: &str| n.split('-').next().unwrap_or(n).to_string();
    let label = company(prov);
    let mut same: Vec<String> = std::fs::read_dir(cloud_storage)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().nfc().collect::<String>())
                .filter(|n| !n.starts_with('.') && company(n) == label)
                .collect()
        })
        .unwrap_or_default();
    same.sort();
    let prov: String = prov.nfc().collect();
    match same.iter().position(|n| *n == prov) {
        Some(i) if i > 0 => format!("{label} ({})", i + 1),
        _ => label,
    }
}

/// 2 つのパスが同じフォルダか（在れば実体で比べる = symlink・大文字小文字を畳む・無ければ字面。どちらも NFC で比べる = 実ディスクは
/// NFD で返ることがある `マイドライブ`）。保存先タブの候補に「今の保存先」の印を付けるのに使う
pub fn same_folder(a: &Path, b: &Path) -> bool {
    let key = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().nfc().collect::<String>();
    key(a) == key(b)
}

/// 置き場の候補
#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    /// 置き場の絶対パス（まだ無いことがある）
    pub path: String,
    /// 画面の表示（[`display_path`]）
    pub display: String,
    /// "default"（`~/OpenCarrel`）/ "cloud"（見つけたクラウドの同期フォルダの中）
    pub kind: &'static str,
    pub exists: bool,
}

/// 候補: 既定の `~/OpenCarrel/`（`Documents`・`Desktop`・`Downloads` は勧めない = 常駐の connectd が OS の許可を求められる）と、
/// 見つけたクラウドの同期フォルダ（`~/Library/CloudStorage/<会社>` の中 = 「マイドライブ」のような最上位の 1 段下・iCloud Drive）の
/// 中の `OpenCarrel/`。会社ごとの特別扱いはしない（どれも同じ規則）
pub fn candidates(home: &Path) -> Vec<Candidate> {
    let mut out = Vec::new();
    let mut push = |p: PathBuf, kind: &'static str| {
        out.push(Candidate {
            display: display_path(&p, home),
            exists: p.is_dir(),
            path: p.to_string_lossy().into_owned(),
            kind,
        })
    };
    push(home.join(FOLDER), "default");
    if let Ok(rd) = std::fs::read_dir(home.join("Library/CloudStorage")) {
        let mut provs: Vec<PathBuf> = rd
            .flatten()
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        provs.sort();
        for prov in provs {
            // 最上位が書けない形（Google Drive の「マイドライブ」等）は 1 段下 = wiki::check_root_as の DRIVE_ROOTS と同じ表
            let inner = ["マイドライブ", "My Drive"].iter().map(|d| prov.join(d)).find(|d| d.is_dir());
            push(inner.unwrap_or(prov).join(FOLDER), "cloud");
        }
    }
    let icloud = home.join("Library/Mobile Documents/com~apple~CloudDocs");
    if icloud.is_dir() {
        push(icloud.join(FOLDER), "cloud");
    }
    out
}

/// 置き場の今の様子（GUI の設定・初回の案内・MCP / CLI の status 用）
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    /// 置き場（設定の値・フルパス。画面は `display` を出す）
    pub root: Option<String>,
    pub display: Option<String>,
    /// 置き場が見えて使える
    pub reachable: bool,
    /// 使えないときの理由（画面に出せる文）
    pub reason: Option<String>,
    /// 印の状態（[`MarkState::code`]。置き場が無い・見えないときは None）
    pub mark: Option<&'static str>,
    /// `pdf_write_mode` の設定の値（未設定は None = 既定の managed）
    pub pdf_write_mode: Option<String>,
    /// 初回の案内を出すか（蔵書が空・置き場も `pdf_write_mode` も未設定）
    pub first_run: bool,
}

/// [`Status`] を作る。ロックの中で設定と件数を読み、ファイルシステムはロックの外
pub fn status<G: Deref<Target = Db>>(db: impl Fn() -> Result<G>, home: &Path) -> Result<Status> {
    let (root, mode, items, device) = {
        let db = db()?;
        let items: i64 = db.conn.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))?;
        (root(&db)?, db.setting("pdf_write_mode")?, items, db.setting(KEY_DEVICE)?.unwrap_or_default())
    };
    let first_run = items == 0 && root.is_none() && mode.is_none();
    let Some(root) = root else {
        return Ok(Status { root: None, display: None, reachable: false, reason: None, mark: None, pdf_write_mode: mode, first_run });
    };
    let (reachable, reason, mark) = match target_for(&root) {
        Target::Library(_) => (true, None, Some(read_mark(&root, &device).code())),
        Target::Unreachable { reason, .. } => (false, Some(reason), None),
        Target::Unset => (false, None, None),
    };
    Ok(Status {
        display: Some(display_path(&root, home)),
        root: Some(root.to_string_lossy().into_owned()),
        reachable,
        reason,
        mark,
        pdf_write_mode: mode,
        first_run,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tmp(PathBuf);
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn tmp(tag: &str) -> Tmp {
        let p = std::env::temp_dir().join(format!("openref-carrel-{tag}-{}-{:x}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&p).unwrap();
        Tmp(std::fs::canonicalize(&p).unwrap())
    }
    fn db_in(dir: &Path) -> Db {
        Db::open(&dir.join("app/openref.sqlite")).unwrap()
    }

    /// 理由の文のフォルダ名: ふつうの名前（OpenCarrel）なら括弧ごと出さない・違う名前のときだけ添える（見えない・Library が無い・Paperpile の中）
    #[test]
    fn reason_names_folder_only_when_unusual() {
        assert_eq!(folder_label(Path::new("/x/OpenCarrel")), "OpenCarrel フォルダ");
        assert_eq!(folder_label(Path::new("/x/研究室の共有")), "OpenCarrel フォルダ（研究室の共有）");
        let t = tmp("label");
        let reason = |root: &Path| match target_for(root) {
            Target::Unreachable { reason, .. } => reason,
            other => panic!("{other:?}"),
        };
        let usual = t.0.join("OpenCarrel");
        let unusual = t.0.join("研究室の共有");
        assert_eq!(reason(&usual), "OpenCarrel フォルダが見えないため、新しい PDF を Mac 内に保存しました");
        assert_eq!(reason(&unusual), "OpenCarrel フォルダ（研究室の共有）が見えないため、新しい PDF を Mac 内に保存しました");
        std::fs::create_dir_all(&usual).unwrap();
        std::fs::create_dir_all(&unusual).unwrap();
        assert_eq!(reason(&usual), "OpenCarrel フォルダの中に Library が見つからないため、新しい PDF を Mac 内に保存しました（このフォルダを選び直すと作り直します）");
        assert!(reason(&unusual).starts_with("OpenCarrel フォルダ（研究室の共有）の中に Library が"), "{}", reason(&unusual));
        let pp = t.0.join("Paperpile/OpenCarrel");
        std::fs::create_dir_all(pp.join("Library")).unwrap();
        assert_eq!(reason(&pp), "OpenCarrel フォルダが Paperpile のフォルダの中にあるため、新しい PDF を Mac 内に保存しました");
    }

    /// この Mac の ID: 1 度だけ作り、2 度目は同じ値・乱数の 32 桁（ホスト名やユーザー名を含まない）
    #[test]
    fn device_id_is_stable_and_random() {
        let t = tmp("dev");
        std::fs::create_dir_all(t.0.join("app")).unwrap();
        let db = db_in(&t.0);
        let a = device_id(&db).unwrap();
        assert_eq!(a, device_id(&db).unwrap());
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|b| b.is_ascii_hexdigit()));
        let host = std::env::var("USER").unwrap_or_default();
        assert!(host.is_empty() || !a.contains(&host));
        let other = Db::open_in_memory().unwrap();
        assert_ne!(a, device_id(&other).unwrap());
    }

    /// 蔵書の印: 作られる・2 度目は書き換えない・別の ID の印は OtherMac・壊れた JSON でも落ちず書き換えない
    #[test]
    fn mark_created_once_warns_other_and_survives_broken() {
        let t = tmp("mark");
        let root = t.0.join("OpenCarrel");
        let st = ensure_layout(&root, "dev-a").unwrap();
        let MarkState::Mine(m) = st else { panic!("{st:?}") };
        assert_eq!((m.format, m.created_by.as_str(), m.library_id.len()), (1, "dev-a", 32));
        for d in ["Library/All Papers", "Shelf", "Note"] {
            assert!(root.join(d).is_dir(), "{d}");
        }
        let file = root.join("Library/library.json");
        let before = std::fs::read(&file).unwrap();
        assert_eq!(ensure_layout(&root, "dev-a").unwrap(), MarkState::Mine(m.clone()));
        assert_eq!(std::fs::read(&file).unwrap(), before, "2 度目は書き換えない");
        assert_eq!(ensure_layout(&root, "dev-b").unwrap(), MarkState::OtherMac(m));
        assert_eq!(std::fs::read(&file).unwrap(), before, "別の Mac からも書き換えない");
        std::fs::write(&file, b"{not json").unwrap();
        assert!(matches!(ensure_layout(&root, "dev-a").unwrap(), MarkState::Broken(_)));
        assert_eq!(std::fs::read(&file).unwrap(), b"{not json", "壊れた印も書き換えない");
        std::fs::write(&file, br#"{"format":1}"#).unwrap();
        assert!(matches!(read_mark(&root, "dev-a"), MarkState::Broken(_)));
        // 巨大なファイル・FIFO・フォルダ → Broken（止まらない・読み切らない）
        std::fs::write(&file, vec![b' '; (MARK_MAX + 1) as usize]).unwrap();
        assert!(matches!(read_mark(&root, "dev-a"), MarkState::Broken(w) if w.contains("大きすぎ")));
        std::fs::remove_file(&file).unwrap();
        let fifo = std::ffi::CString::new(file.to_string_lossy().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
        assert!(matches!(read_mark(&root, "dev-a"), MarkState::Broken(_)));
        assert!(matches!(ensure_layout(&root, "dev-a").unwrap(), MarkState::Broken(_)), "FIFO を印に置き換えない");
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(matches!(read_mark(&root, "dev-a"), MarkState::Broken(_)));
        std::fs::remove_dir(&file).unwrap();
        std::fs::write(&file, b"{not json").unwrap();
        // 一時ファイルが残らない
        let left: Vec<_> = std::fs::read_dir(root.join("Library")).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with('.')).collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// 同じ置き場を同時に選ぶ 8 本: 印は 1 つ・全員が同じ印を読む
    #[test]
    fn mark_concurrent_creation_single_winner() {
        let t = tmp("race");
        let root = t.0.join("OpenCarrel");
        let bar = std::sync::Arc::new(std::sync::Barrier::new(8));
        let hs: Vec<_> = (0..8)
            .map(|_| {
                let (root, bar) = (root.clone(), bar.clone());
                std::thread::spawn(move || {
                    bar.wait();
                    ensure_layout(&root, "dev-a").unwrap()
                })
            })
            .collect();
        let ids: std::collections::BTreeSet<String> = hs
            .into_iter()
            .map(|h| match h.join().unwrap() {
                MarkState::Mine(m) => m.library_id,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(ids.len(), 1);
    }

    /// 選ぶ: 名前の規則・作る・検査（~/Library・クラウドの最上位・Paperpile・symlink の実体）・設定に保存・別の Mac の印は警告で受ける
    #[test]
    fn choose_rules() {
        let t = tmp("choose");
        let home = t.0.join("home");
        std::fs::create_dir_all(home.join("Library/CloudStorage/GoogleDrive-x@example.com/マイドライブ/Paperpile")).unwrap();
        std::fs::create_dir_all(home.join("Library/CloudStorage/Dropbox")).unwrap();
        std::fs::create_dir_all(home.join("Library/Application Support/OpenRef")).unwrap();
        let db = Db::open(&home.join("Library/Application Support/OpenRef/openref.sqlite")).unwrap();
        let m = std::sync::Mutex::new(db);
        let lock = || m.lock().map_err(|_| CoreError::BadInput("lock".into()));
        // ホームを選ぶ → ~/OpenCarrel（~/Library と重ならない）
        let c = choose(&lock, &home, &home).unwrap();
        assert_eq!(c.root, home.join("OpenCarrel"));
        assert!(matches!(c.mark, MarkState::Mine(_)));
        assert_eq!(root(&m.lock().unwrap()).unwrap(), Some(home.join("OpenCarrel")));
        // クラウドの最上位（マイドライブ）を選ぶ → その中の OpenCarrel（可）
        let gd = home.join("Library/CloudStorage/GoogleDrive-x@example.com/マイドライブ");
        assert_eq!(choose(&lock, &gd, &home).unwrap().root, gd.join("OpenCarrel"));
        // CloudStorage そのもの・iCloud の最上位 → 不可（作った空のフォルダは消す）。会社の直下（Google の最上位）の判定は Note と同じ
        // = wiki::check_root_as に任せる（実物の Google Drive は最上位に作れないので mkdir が失敗する）
        let cs = home.join("Library/CloudStorage");
        assert!(choose(&lock, &cs, &home).is_err());
        assert!(!cs.join("OpenCarrel").exists());
        let md = home.join("Library/Mobile Documents");
        std::fs::create_dir_all(&md).unwrap();
        assert!(choose(&lock, &md, &home).is_err());
        assert!(!md.join("OpenCarrel").exists());
        // ~/Library の中・app_dir の中 → 不可
        assert!(choose(&lock, &home.join("Library/Application Support"), &home).is_err());
        // Paperpile の中 → 不可（何も作らない）
        let pp = gd.join("Paperpile");
        let e = choose(&lock, &pp, &home).unwrap_err().to_string();
        assert!(e.contains("Paperpile"), "{e}");
        assert!(std::fs::read_dir(&pp).unwrap().next().is_none(), "Paperpile の中に何も作らない");
        // Paperpile の中を指す symlink（名前は OpenCarrel）→ 実体で判定して不可
        std::fs::create_dir_all(pp.join("x")).unwrap();
        let link = home.join("Docs");
        std::fs::create_dir_all(&link).unwrap();
        std::os::unix::fs::symlink(pp.join("x"), link.join("OpenCarrel")).unwrap();
        assert!(choose(&lock, &link.join("OpenCarrel"), &home).unwrap_err().to_string().contains("Paperpile"));
        assert!(std::fs::read_dir(pp.join("x")).unwrap().next().is_none());
        // 親が無い → 不可
        assert!(choose(&lock, &home.join("nope/deeper/OpenCarrel"), &home).is_err());
        // 既にある置き場の中（Library・All Papers・Shelf・その中の OpenCarrel という名前）を選ぶ → その置き場（中に別の置き場を作らない）
        let mine = home.join("OpenCarrel");
        for inner in [mine.join("Library"), mine.join("Library/All Papers"), mine.join("Shelf"), mine.join("Note")] {
            assert_eq!(choose(&lock, &inner, &home).unwrap().root, mine, "{inner:?}");
            assert!(!inner.join("OpenCarrel").exists(), "{inner:?} の中に作った");
        }
        std::fs::create_dir_all(mine.join("Shelf/OpenCarrel")).unwrap();
        assert_eq!(choose(&lock, &mine.join("Shelf/OpenCarrel"), &home).unwrap().root, mine);
        assert!(!mine.join("Shelf/OpenCarrel/Library").exists());
        // symlink 越しに置き場の中を指す → 実体の祖先の置き場
        std::os::unix::fs::symlink(mine.join("Library"), home.join("lib-link")).unwrap();
        assert_eq!(choose(&lock, &home.join("lib-link"), &home).unwrap().root, mine);
        assert!(!home.join("lib-link/OpenCarrel").exists() && !mine.join("Library/OpenCarrel").exists());
        // 字面だけが置き場の中（symlink を解くと外）→ 字面の祖先の置き場を採る
        let outside = home.join("elsewhere/dir");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, mine.join("Shelf/out-link")).unwrap();
        assert_eq!(choose(&lock, &mine.join("Shelf/out-link"), &home).unwrap().root, mine);
        assert!(!outside.join("OpenCarrel").exists(), "symlink の先に作った");
        // 別の Mac が作った印のある置き場 → 受けて OtherMac を返す
        let shared = home.join("Library/CloudStorage/Dropbox/OpenCarrel");
        ensure_layout(&shared, "another-mac").unwrap();
        let c = choose(&lock, &shared, &home).unwrap();
        assert!(matches!(c.mark, MarkState::OtherMac(_)), "{:?}", c.mark);
        assert_eq!(root(&m.lock().unwrap()).unwrap(), Some(shared.clone()));
        let s = status(&lock, &home).unwrap();
        assert_eq!((s.reachable, s.mark, s.display.as_deref()), (true, Some("other_mac"), Some("Dropbox/OpenCarrel")));
    }

    /// 祖先を遡るのはホームの直下まで: `~/Library/library.json`（macOS の ~/Library に偶然ある・`{}`）があっても、ホームの中の
    /// フォルダを選べる。印として読めない `library.json` は祖先の置き場として採らない（置き場の形があれば採る）
    #[test]
    fn ancestors_stop_below_home_and_need_a_real_mark() {
        let t = tmp("anc");
        let home = t.0.join("home");
        std::fs::create_dir_all(home.join("Library/Application Support/OpenRef")).unwrap();
        std::fs::create_dir_all(home.join("Work")).unwrap();
        std::fs::write(home.join("Library/library.json"), b"{}").unwrap();
        let m = std::sync::Mutex::new(Db::open(&home.join("Library/Application Support/OpenRef/openref.sqlite")).unwrap());
        let lock = || m.lock().map_err(|_| CoreError::BadInput("lock".into()));
        assert_eq!(choose(&lock, &home.join("Work"), &home).unwrap().root, home.join("Work/OpenCarrel"));
        // ホームそのものに本物の印があっても（ホームは置き場にしない）採らない
        std::fs::write(home.join("Library/library.json"), br#"{"format":1,"library_id":"x","created_by":"y","created_at":"z"}"#).unwrap();
        assert_eq!(resolve_pick(&home.join("Docs"), &home), home.join("Docs/OpenCarrel"));
        // 印として読めない（`{}`）祖先は採らない・置き場の形（Library/All Papers）があれば採る
        let p = home.join("Proj");
        std::fs::create_dir_all(p.join("Library")).unwrap();
        std::fs::write(p.join("Library/library.json"), b"{}").unwrap();
        std::fs::create_dir_all(p.join("sub")).unwrap();
        assert_eq!(resolve_pick(&p.join("sub"), &home), p.join("sub/OpenCarrel"));
        std::fs::create_dir_all(p.join("Library/All Papers")).unwrap();
        assert_eq!(resolve_pick(&p.join("sub"), &home), p);
        // ホームの外: /Volumes/<vol>/<x> から下だけ（範囲の判定）
        assert!(ancestor_ok(Path::new("/Volumes/V/x"), &home) && !ancestor_ok(Path::new("/Volumes/V"), &home));
        assert!(!ancestor_ok(Path::new("/"), &home) && !ancestor_ok(&home, &home) && !ancestor_ok(Path::new("/Library"), &home));
    }

    /// 書き先: 未設定 = Unset・見える = Library・消えた（未マウント）= Unreachable・戻ったら Library・Paperpile の中 = Unreachable
    #[test]
    fn write_target_follows_visibility() {
        let t = tmp("target");
        let db = Db::open_in_memory().unwrap();
        assert_eq!(write_target(&db).unwrap(), Target::Unset);
        let root = t.0.join("OpenCarrel");
        db.set_setting(KEY_ROOT, &root.to_string_lossy()).unwrap();
        assert!(matches!(write_target(&db).unwrap(), Target::Unreachable { .. }));
        std::fs::create_dir_all(&root).unwrap();
        // 置き場はあるが Library/ だけが無い = 降格（選び直すと作り直す、と言う）
        assert!(matches!(write_target(&db).unwrap(), Target::Unreachable { reason, .. } if reason.contains("選び直す")));
        std::fs::create_dir_all(root.join("Library")).unwrap();
        assert_eq!(write_target(&db).unwrap(), Target::Library(root.join("Library")));
        let pp = t.0.join("paperpile/OpenCarrel");
        std::fs::create_dir_all(&pp).unwrap();
        db.set_setting(KEY_ROOT, &pp.to_string_lossy()).unwrap();
        assert!(matches!(write_target(&db).unwrap(), Target::Unreachable { reason, .. } if reason.contains("Paperpile")));
        db.set_setting(KEY_ROOT, "").unwrap();
        assert_eq!(write_target(&db).unwrap(), Target::Unset);
    }

    /// 候補: 既定の ~/OpenCarrel・CloudStorage の各社（最上位が「マイドライブ」型なら 1 段下）・iCloud Drive。表示にアカウント名を出さない
    #[test]
    fn candidates_and_display() {
        let t = tmp("cand");
        let home = t.0.clone();
        std::fs::create_dir_all(home.join("Library/CloudStorage/GoogleDrive-someone@example.com/My Drive")).unwrap();
        std::fs::create_dir_all(home.join("Library/CloudStorage/OneDrive-Personal")).unwrap();
        std::fs::create_dir_all(home.join("Library/CloudStorage/GoogleDrive-other@example.org/マイドライブ")).unwrap();
        std::fs::create_dir_all(home.join("Library/CloudStorage/.hidden")).unwrap();
        std::fs::create_dir_all(home.join("Library/Mobile Documents/com~apple~CloudDocs")).unwrap();
        let c = candidates(&home);
        let shown: Vec<(&str, &str)> = c.iter().map(|c| (c.kind, c.display.as_str())).collect();
        assert_eq!(
            shown,
            [
                ("default", "~/OpenCarrel"),
                ("cloud", "GoogleDrive/マイドライブ/OpenCarrel"),
                ("cloud", "GoogleDrive (2)/My Drive/OpenCarrel"),
                ("cloud", "OneDrive/OpenCarrel"),
                ("cloud", "iCloud Drive/OpenCarrel"),
            ]
        );
        assert!(c.iter().all(|c| !c.display.contains("someone") && !c.display.contains("other@")));
        assert_eq!(display_path(Path::new("/Volumes/X/OpenCarrel"), &home), "/Volumes/X/OpenCarrel");
    }

    /// 初回の案内: 蔵書が空・置き場も pdf_write_mode も未設定のときだけ（「後で」= managed を書けば出ない）
    #[test]
    fn first_run_condition() {
        let m = std::sync::Mutex::new(Db::open_in_memory().unwrap());
        let lock = || m.lock().map_err(|_| CoreError::BadInput("lock".into()));
        let home = std::env::temp_dir();
        assert!(status(&lock, &home).unwrap().first_run);
        m.lock().unwrap().set_setting("pdf_write_mode", "managed").unwrap();
        assert!(!status(&lock, &home).unwrap().first_run);
        m.lock().unwrap().delete_setting("pdf_write_mode").unwrap();
        m.lock().unwrap().conn.execute("INSERT INTO items (key, csl) VALUES ('ITEM0001', '{}')", []).unwrap();
        assert!(!status(&lock, &home).unwrap().first_run);
    }
}
