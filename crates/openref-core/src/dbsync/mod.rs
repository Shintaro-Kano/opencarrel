//! 蔵書（Library）の同期 = Mac ごとの変更ログを置き場の `Library/_sync/` に出し、他の Mac の分を混ぜる。
//! 画面は持たない。呼び手 = CLI `openref dbsync`・常駐（connectd と .app が [`cycle`] の周期の糸を自分の接続で回す）・
//! 同期の窓（app の command が `run`・`status`・`lists` などを呼ぶ）。
//! 同期が切（既定）の間は、置き場にも DB の控えにも 1 バイトも書かない。何も変わらない回も置き場に書かず、DB にも COMMIT しない
//! （他の接続の `data_version` を進めない）。その回の時刻は `<app_dir>/dbsync-<DB のファイル名>.ok` にだけ書く（状態は DB と新しい方を出す）。
//!
//! # 置き場の形
//!
//! ```text
//! Library/_sync/
//!   format.json                  {"format":2,"read_min":1,"write_min":1}（畳んだ後は "write_min":2 と "epoch"）
//!   devices/<ID>.json            その Mac だけが書く（tmp に書いて rename で置き換える）
//!   log/<ID>/<番号>.jsonl         変更のバッチ。書いたら書き換えない。番号は 1 から抜けなく増える（10 桁の 0 埋め）
//!   pack/<ID>/<番号>.jsonl.gz     その Mac が知っている全体（gzip）。番号 = 自分の log をどこまで含むか
//!   tmp/<ID>/                    書きかけ（自分の分だけ）
//! ```
//!
//! - `<ID>` = 同期用の ID（乱数 32 桁の 16 進）。`carrel_root` の `device_id`（蔵書の印の判定）とは別に、DB の `sync_state` に持つ
//!   （DB を古い写しに戻すと ID と番号が一緒に戻る = 巻き戻りを検出できる。採り直すのは同期用の ID だけ）
//! - `format.json`: `read_min` より古いアプリは読まない・`write_min` より古いアプリは読むだけ。無ければ読み書きの enable が
//!   「無ければ置く」で作る（変更の行の形は版 1 のまま = 新しく作る置き場は `read_min`・`write_min` とも 1）。
//!   `epoch` = 置き場の世代（履歴を畳むたびに変わる乱数・[`compact`]）。DB の `sync_state.epoch` と違えば、読みも書きもせずに止まる
//!   （繋ぎ直すまで = `sync_state.epoch_moved = 1`・その間は蔵書の編集の口も閉じる）。世代のある置き場の log と pack の頭の行は
//!   `"epoch"` を持ち、置き場の世代と違う物は読まない
//! - 読むだけで繋ぐ（[`enable_mode`] の `readonly`・[`access`]）: 置き場に 1 バイトも書かない（`devices/`・`tmp/` も作らない）。
//!   既にある `format.json` が要る。蔵書の編集の口は閉じる（DB のトリガー）。読み書きで繋いでいて、同期の回で置き場の `_sync/`
//!   が書き込みを拒んだら（権限・読むだけのファイルシステム）読むだけに落とし、理由を状態に出す（PDF の置き場への書き込みが
//!   拒まれたときは落とさない = その PDF は Mac 内に保存する）
//! - `devices/<ID>.json` = `{"format":2,"id","name","incarnation","last_seq","read":{ID:番号},"pack_seq","updated_at"}`。`name` = 利用者が
//!   付けた表示名（`sync_state.device_name`）か既定の `Mac <ID の頭 4 桁>`（ホスト名・ユーザー名は書かない）。
//!   中身（`updated_at` 以外）が変わったときだけ書く。変化が無ければ `updated_at` の書き直しは 1 日 1 回まで。
//!   ID を採り直した Mac は、古い ID の記録に `retired_by`（新しい ID）を書く
//! - クラウドのフォルダは readdir を拒む事がある（stat と open は通る）→ log は `<次の番号>.jsonl` を直に開く。readdir は
//!   `devices/`（Mac の発見）と `pack/<ID>/`（pack の発見）と片付けにだけ使う。`devices/` が読めない・知っている Mac
//!   （`sync_read` にある・自分）の記録が開けない → 「見えない」とし、片付けをしない
//! - 想定外の名前（`log/`・`pack/`・`devices/` の中の形の違う名前・`_sync` の兄弟の `_sync (1)` の類）→ その Mac の分
//!   （名前から ID が判らなければ全体）を止めて状態に出す（同じ ID を 2 つの DB が使った・クラウドの衝突の写しの兆し）
//!
//! ## log の 1 ファイル
//!
//! 1 行 1 JSON（UTF-8・`\n`）。先頭が頭の行・末尾が検査の行・間が変更の行。
//!
//! ```text
//! {"h":{"format":1,"device":"<ID>","seq":42,"inc":"<incarnation>"}}
//! {"t":"item","k":"AB12CD34","o":"<作り主>","f":"csl.DOI","v":"10.1/x","c":"<時計>","p":"<前の時計>","d":"<ID>"}
//! {"end":{"lines":N,"sha256":"<頭の行から最後の変更の行の改行までの sha256>"}}
//! ```
//!
//! - `t` = 種類（`item`・`collection`・`tag`・`attachment`・`annotation`・`note`・`search`）・`k` = key（表の 8 桁の key。
//!   tag は名前の NFC + `to_lowercase`・search は名前の NFC）
//! - `o` = 作り主。同期が入の間に作った物は `"<ID>:<時計>"`・同期より前からある物は `"legacy:<date_added>"`（collection は
//!   date_added が無いので定数 `legacy`）= 同じ DB の写しは同じ作り主・起源の違う DB の同じ key は衝突として止まる・tag と search は null
//! - `f` = 項目（`$new` = 作った・`$del` = 物理削除の墓標・他は下の表）・`v` = 値（JSON）
//! - `c` = hybrid logical clock（16 桁の 16 進 = 上位 48 bit が UNIX ミリ秒・下位 16 bit が数え。字の比較 = 時計の比較）
//! - `p` = この値で上書きした値の時計（無ければ null）。同時の変更の判定に使う
//! - `d` = 書いた Mac（pack では値ごとに元の Mac）
//! - 1 回の出しが 5000 行を超えたら log でなく pack 1 本で出す（その番号の log は作らない）。1 本の log は 5000 行まで
//! - 読む側の上限: 1 行 4 MiB・log 16 MiB・pack の gz 64 MiB・展開後 256 MiB（展開後の大きさは数えるだけの 1 回目で確かめる）。
//!   超えたら読まずに記録する
//!
//! ## pack の 1 ファイル（gzip を解いた中身）
//!
//! ```text
//! {"h":{"format":1,"device":"<ID>","pack":40,"inc":"…","covers":{"<ID>":40,"<他>":17},"counts":{"item":3012,…}}}
//! {"t":"item","k":"AB12CD34","o":"…","f":"$new","v":null,"c":"…","d":"…"}       … 物ごとに作った行・項目の勝った値
//! {"t":"item","k":"ZZ99ZZ99","o":"…","f":"$del","v":null,"c":"…","d":"…"}       … 墓標は消さずに持ち続ける
//! {"t":"item",…}                                                                 … 保留と隔離の行もそのまま入れる
//! {"raw":"<型が合わず飛ばした行の字>"}                                              … 飛ばした行も入れる（新しい版が読める）
//! {"end":{"lines":N,"sha256":"…"}}
//! ```
//!
//! - `covers` = 含む範囲（Mac ごとの log の番号）= `sync_read` と自分の番号。保留・隔離・飛ばした行は pack に入れて運ぶので、
//!   覆った事にしてよい。`counts` = 生きている物の数（繋ぐ前の下見に使う）
//! - pack を読むのは log を読むのと同じ混ぜ方（項目ごとの勝ち負けは冪等・順不同）
//!
//! # 物と項目
//!
//! | 種類 | 項目 | 値の型 |
//! |---|---|---|
//! | item | `csl.<CSL の最上位の鍵>`（著者の配列は 1 項目）・`starred`・`date_added`・`date_modified`・`deleted_at`・`col:<collection の key>`・`tag:<tag の key>` | csl.* = 任意の JSON（null = 鍵が無い）・starred / col / tag = bool・日時 = 文字列 / null |
//! | collection | `name`・`parent`（親の key / null）・`deleted_at` | 文字列 / null |
//! | tag | `name`・`color`・`sort_order`・`alive` | 文字列・文字列 / null・整数・bool |
//! | attachment | `item`・`kind`・`path`（`Library/` からの相対 / 空）・`md5`・`page_count`・`edition`・`doi_check`・`date_added` | 文字列 / 整数 / null |
//! | annotation | `attachment`・`author`・`kind`・`color`・`comment`・`page`・`quote`・`prefix`・`suffix`・`rects`・`sort_key`・`date_added`・`date_modified` | 文字列 / 整数 / null |
//! | note | `item`・`author`・`content_md`・`date_added`・`date_modified` | 文字列 |
//! | search | `query_json`・`alive` | 文字列・bool |
//!
//! - 所属は item の項目（要素ごとの足す / 外す）。中間表の id は出さない
//! - tag と search は名前が同一性 = 墓標を使わず `alive`（行が無くなった差は `alive=false`）
//! - 添付の `mode` は出さない（Mac ごとの意味の値）。受けた側が表に作る添付は `Library/` の中の物だけ = `linked`
//!   （置き場の中の添付は書く口が `linked` で作る）
//! - `date_modified` は混ぜるが、負けても「上書きされた変更」に残さない
//! - **同期しない物**: settings の全部・`retraction_flags`・`fulltext`・`creators_index`・`journal_keys`・`items_fts`・`import_*`・
//!   `tags.import_key`・各表の整数 id・生成列。item の CSL を書いたら派生物は `ingest` の索引の関数で作り直す
//! - 手元に同期の key が同じになるタグが 2 行ある（書く口は NFC に揃えず、NOCASE は ASCII だけを畳む）→ その key のタグと所属は
//!   出さず・表にも書かず、状態に出す
//!
//! # 時計
//!
//! - 同期が一度も時計を付けていない値（enable の時点で既にあった物・切の間に作った物）= 実際の時計より必ず小さい帯の中で、その物の
//!   `date_modified` の順の時計（ミリ秒を 8 bit 右にずらした値を時計のミリ秒の欄に入れる・無い種類は `clock::MIN`）。
//!   相手の実際の編集には必ず負け、同じ DB の写しどうしは同じ時計・後で編集した写しが勝つ
//! - 同期が入の間の編集 = `max(outbox の at の時計, 上書きした値の時計 + 1)`（同期の回の時刻でなく編集の時刻）
//! - 一度時計の付いた物が切の間に変わっていた差 = enable の時刻（enable が積む outbox の at）
//! - 今より 5 分を超えて未来の行は保留（その時刻が来たら混ぜる・全体は止めない）。自分の時計が壁時計より 5 分以上先なら状態に出す
//!
//! # 手元の DB（migration v11・v12）
//!
//! - `sync_gate`（1 行）: `enabled`・`applying`・`readonly`。トリガーは `enabled = 1 AND applying = 0` のときだけ積む。
//!   `readonly = 1` の間は蔵書の表への書き込みを BEFORE トリガーが断る（添付の `md5`・`page_count` だけの更新は通す）
//! - `sync_state` の v12 の列: `readonly`（選んだ繋ぎ方）・`readonly_why`（書き込みを拒まれて落とした理由）・`epoch`・`epoch_pending`・
//!   `device_name`・`epoch_moved`（履歴が別の Mac で畳まれて止まっている）。`sync_devwait` = 記録（`devices/<ID>.json`）が読めないまま待っている Mac といつから
//! - `sync_outbox`: 変わったかもしれない物（種類・key・壁時計・enable が積んだ印）。消すのは同期の回が読んだ seq まで
//! - `sync_state`（1 行）: 同期用の ID・incarnation（無ければ作る・ID の採り直しでだけ変える）・時計・番号・最後に揃った時刻・
//!   最後に書いた `devices/` の中身・止まっている理由
//! - `sync_obj`（作り主・作った時計・墓標）・`sync_field`（項目ごとの勝った値・時計・Mac・上書きした時計）=「前に出した姿」と
//!   「項目ごとの時計」を兼ねる
//! - `sync_out`（出す前の行）・`sync_read`（Mac ごとの読んだ番号）・`sync_held`（未来の行）・`sync_conflict`（上書きされた変更）・
//!   `sync_skipped`（飛ばした行・読まなかったファイル・表に書けなかった物）・`sync_quarantine`（作り主の負けた物の行）
//! - `<app_dir>/dbsync-id-<DB のファイル名>.json` = DB の外の印（同期用の ID と incarnation）。`sync_state` と合わない・書ける所に
//!   無ければ DB が写された（`.backup`）と見て ID を採り直す。印が読めない・書けない所では照合しない（`devices/` の記録で見る）
//! - `sync_obj.stuck` = 表の姿が控えの書くはずの姿と食い違ったまま残る物と、印を付けた時点の表の姿（`stuck_row`）。
//!   理由を問わない（CHECK・NOT NULL・FK に合わない値・置き場の Library/ が見えない・外を指すパス・親の閉路・手元の key の重なりなど）。
//!   印を付けるのは 2 か所: 表へ書いた後（`mark` = 表の姿と控えを比べて決める）と、差を出すとき（`diff_obj` = Library/ が見えない回の
//!   手元のパスの変更・手元で key が重なっている物と、key の重なるタグの所属が控えと違う文献 = 控えの姿を添える）。
//!   表に行が無い物は手元の編集が起きないので姿を持たない（書かなかった・書けなかった物は `stuck_row` なしの印 = 試し直すだけ）。印のある間は控えと比べた差を出さず、`stuck_row` から手元で変えた項目だけを出し、
//!   出したらその場で `stuck_row` を今の姿にする（墓標の物は出さない）。key が重なっている間の `stuck_row` は重なる行の姿の並び
//!   （`$rows`）= 重なりが解けた回に、どれとも違う値だけを手元の編集として出す。重なっている間は差を出さず、表にも書かない。
//!   毎回、差を全部出した後に、印のある物を 500 物ずつのトランザクションで表へ出し直してみる。重なりが解けたタグ（印に `$rows` を
//!   持っていた物・控えに無かった物）の差を出すときは、そのタグの付いた文献を outbox に積み直す（重なっている間の付け外しを出す）。
//!   添付の `stuck_row` は表の元のパスも持つ（見えない回に付けた印も、見える回にパスを比べられる）。Library/ が見えない回は、添付の
//!   パスの差を出さず outbox に残す（パス以外の差は出す）。見えない回の手元のパスの変更は、控えのパスに当たる姿を印に添えて保つ
//! - `sync_obj.local` = 表に行があった物の印。表から行が無くなった差を削除（墓標・`alive=false`）として出すのは、この印のある物だけ
//!   （届いたが表に書けなかった物を手元の削除と取り違えない）
//! - `sync_wait`（末尾の検査が合わないまま待っているファイルと、いつから）・`sync_badfile`（読めなかった pack = 大きさと更新時刻が
//!   同じ間は開き直さない・止まっている理由は出し続ける。開けない・読めないだけの物は覚えずに次の回にまた試す）・`sync_read.retired`（ID の採り直しで退いた自分の古い ID）・`sync_state.app_version`（版が変わったら
//!   飛ばした行を読み直す）
//! - トリガー: 蔵書の表（items・collections・collection_items・tags・item_tags・attachments・annotations・notes・saved_searches）の
//!   AFTER INSERT / UPDATE / DELETE。中間表は親の item の key を引いて積む（親の削除の連鎖の中では引けない = 積まない・item 自身が積む）。
//!   tag の改名はそのタグの付いた item も積む。蔵書の表を `INSERT OR REPLACE` で書く口は無い（試験で検査する）
//!
//! # 同期の 1 回（`run`）
//!
//! 0. 切 → 何もしない。置き場が未設定・見えない・形式の版が読めない → 何もしないで状態に出す。回の排他
//!    `<app_dir>/dbsync-<DB のファイル名>.lock`（`File::try_lock`）が取れなければ「別のプロセスが同期中」で戻る
//! 1. ID の検査（出し残しより先）: DB の外の印・`devices/<自分>.json`（incarnation が違う・`last_seq` が DB の出し切った番号より大きい）
//!    → 新しい ID と incarnation を採る。古い ID は他の Mac と同じ扱い（`sync_read` に DB が出し切った番号から入れる）。
//!    古い ID の `sync_out` は捨て（中身は控えにある）、新しい ID で pack を 1 本出す。古い ID の番号には書かない
//! 2. 出し残し: `sync_out` の番号ごとにファイルに出す・出し残しの pack を出す
//! 3. 読み（IMMEDIATE の外・8 並列）: Mac ごとに `sync_read` の次の番号から読み、その Mac の分をすぐ書く（全部の Mac の分を持たない）。
//!    末尾の検査が無い・合わない・一時的に開けない → そこで待つ（いつから未着かを記録・飛ばした行には残さない）。
//!    次の番号の log が無い・恒久的に読めない（上限・頭が合わない・世代が違う）
//!    → そこを覆う pack があれば pack を読む。未読（`devices/` の `last_seq` との差）が 32 を超え、覆う pack があれば pack を先に読む。
//!    pack の `covers` は、その Mac の記録の番号を超える値を信じない
//! 4. 書き（短い `BEGIN IMMEDIATE` を重ねる。1 本の log・pack の 2000 行・outbox の 500 物ごと）。どの回も始めに outbox の差を出す
//!    （取り込みが、まだ差になっていない手元の編集を上書きしない）:
//!    1. outbox → 物ごとに「表の行を項目に直した値」と「控えから表に書く値」の差 → 時計を付けて `sync_field` と出す行（`sync_out` の
//!       未封の番号 0）へ。outbox の読んだ分を消す
//!    2. `applying = 1` → 行を混ぜる → 触った物と、それを待っていた物（子・所属・注釈・子のフォルダ）を表に書く（物ごとに SAVEPOINT）
//!    3. `sync_read` が読みの時点と同じ事を確かめて進める → `applying = 0` → COMMIT
//!    4. どの回も最後にフォルダの閉路を直し、collection の表の親を控えに揃える
//!    5. 最後の回: 時刻の来た保留を混ぜる・見つけた Mac を `sync_read` に覚える（readdir が拒まれる回も番号を直に開ける）・
//!       出す行を封じる（5000 行まで = log の番号を振る・超える = pack の番号を 1 つ採る）
//! 5. 出す（COMMIT の後・DB の書きの鍵を持たない）: `tmp/<ID>/` に書き切る（検査の行まで）→ fsync → 置くの鍵
//!    `<app_dir>/dbsync-place-<DB のファイル名>.lock` の下で「切でないか」を確かめて「無ければ置く」の rename → 1 本ごとに短い書きで
//!    `sync_out` を消して番号を進める。既にあって中身が同じ → 出し済み。違う → 同じ ID を別の DB が使っている = 1. と同じく
//!    ID を採り直す。出し切ったら `devices/` を（変われば）同じ形で置き換える。pack の中身は読むだけのトランザクションで作る
//!    出す前に、出したと記録している自分の物（最新の pack・それより後の log・`devices/<自分>.json`）が置き場に在るかを番号で直に
//!    確かめる（readdir に頼らない・NotFound のときだけ無いと見る）。無ければ pack は新しい番号を採って今の姿で出し直し
//!    （消えた番号は書き直さない = 同じ番号は同じ中身のまま。読む側は次の番号の log が無ければ、そこを覆う pack を読む）、
//!    `devices/` は書き直す。確かめるのは置き場の世代が自分の物と確かめた読み書きの回だけ（見えない回は「消えた」と見なさない）
//! 6. 自分の log が前の pack から 32 番を超えたら pack を出し、片付ける
//!
//! ## 落ちた所ごとの立ち直り
//!
//! - 書きの途中 → ROLLBACK（outbox も読む位置もそのまま）。どの回で切れても冪等（混ぜ方が冪等・読む位置はその単位で進める）
//! - COMMIT の後・出す前 → `sync_out` に残る → 次の回の 2. が同じ番号・同じ中身で出す
//! - tmp に書いた後・rename の前 → tmp は捨てる・中身は `sync_out` から作り直す
//! - rename の後・`sync_out` を消す前 → 次の回に「既にあって中身が同じ」= 出し済み
//! - `devices/` を書く前 → 次の回に書く（`last_seq` が DB より小さいのは巻き戻りではない）
//! - 出した後に置き場から消えた（同時に畳んだ別の Mac の消す・利用者の手）→ 次の回が 5. の確かめで出し直す
//!
//! ## 2 つのプロセスが同時に回したとき
//!
//! 手元の鍵は 2 つ。回の排他 `dbsync-<DB>.lock` = 回（`run`・`pack`）を 1 つのプロセスだけにする（待たずに「同期中」で戻る）。
//! 置くの鍵 `dbsync-place-<DB>.lock` = 置き場への rename と片付けの消す間だけ持つ（「切でないか」の確かめと組）。取る順は
//! 回の排他 → 置くの鍵。置くの鍵と DB の書きの鍵（`BEGIN IMMEDIATE`）は同時に持たない。DB の書きは IMMEDIATE で直列。
//! 普通の書き込みが積んだ outbox の行は seq が読んだ所より大きいので消されない。`applying = 1` は同じトランザクションの中でだけ立つ。
//!
//! # 混ぜ方
//!
//! - 項目ごとに時計の新しい方。同じ時計は Mac の ID の字の大きい方
//! - 負けた値は、値が違い、受けた行の `p` が手元の時計と違う（または手元の値の `p` が受けた行の時計と違う）ときだけ残す
//! - `$del` は常に勝つ（その物の項目を捨てる・後から来た行も捨てる）
//! - 作り主: 同じ key で作り主が違えば、作り主の字の小さい方が残り、他方の行は隔離（先に取り込んだ方が後から負けたら入れ替える =
//!   届く順に依らない）。key は変えない
//! - 取り込んだ行の時計で自分の時計を進める（未来の保留を除く）
//!
//! ## 表への書き方（控え = `sync_obj` と `sync_field` から作る）
//!
//! - 表に行を作るのは `$new` があり・墓標が無く・親（item / attachment）が表にあり・NOT NULL の項目が揃った物だけ
//! - 物が表に出た / 消えたら、それを待っていた物も同じ回に書く（item → 添付・ノート / 添付 → 注釈 / collection → 子のフォルダと
//!   所属する item / tag → 付いた item）= 届く順で表が違わない
//! - 物ごとに SAVEPOINT。CHECK に合わない値などで失敗した物は飛ばして記録（回の全体は巻き戻さない）
//! - item の CSL = `csl.*` の null でない項目の JSON。書いたら `ingest` の索引を貼り替える。消すときは `items_fts` も消す
//! - collection の `parent` が表に無い → 親なしで置く。消すときは先に子を親なしに付け替える（`parent_id` に ON DELETE が無い）
//! - 添付の `path`: 空 → 行を作らない（その注釈も）・既にある行は書き換えない（作り主に依らず）。空でない → 相対として検査
//!   （絶対・`..`・NUL を拒む）→ `<置き場>/Library/<相対>` の実体（無ければ存在する所までの祖先）を symlink を解いて `Library/` の中か
//!   確かめる（`inside_library` = 開くときの検査にも使える）。外なら行を作らず記録
//! - 出す側の添付の `path`: 実体が `<置き場>/Library/` の中なら相対・外なら空
//!
//! ## フォルダの閉路
//!
//! 取り込みの最後に控えの `parent` で閉路を探し、閉路の中で時計のいちばん古い `parent`（同じ時計は Mac の ID・key）を親なしにして
//! 自分の変更として出す（どの Mac が直しても同じ辺が同じ値 = 揃う）。
//!
//! # 片付けと pack（`pack`）
//!
//! - pack = 控えの全部（墓標・保留・隔離・飛ばした行を含む）。番号 = 自分の log の出し切った番号
//! - 自分の log の番号 n を消してよい = 自分の最新の pack が n を覆い、全部の Mac の `read[自分]` ≥ n（`updated_at` が 30 日より前の
//!   Mac・退いた ID（記録に `retired_by`）は待たない = 戻ったら pack で越える）。`devices/` が見えないときは消さない。古い pack は最新の 2 本を残す
//! - enable の直後の最初の出しは pack 1 本（1 回の出しが 5000 行を超えると pack になる）
//!
//! # enable / disable / 下見 / 状態
//!
//! - `enable`: 置き場が未設定・見えない → 断る。前に `backup/pre-sync-*`。`_sync/` と `format.json` を作り、ID と incarnation を
//!   （無ければ）作る。`enabled = 1` にし、表の行と `sync_obj` の key を全部 outbox に積む（切の間の完全な削除の墓標も出る）
//! - `enable_replace`（置き換えて繋ぐ）: 置き場の他の Mac の文献を下見が数えられて 1 件以上・切で・控え（`sync_obj`）が空の DB だけ。
//!   写し（`pre-replace-*`・自動では消さない）を取れた事を確かめ → 切のまま 1 つの書きで蔵書の行と派生物を外す（outbox にも控えにも積まない = 相手に削除が出ない・PDF のファイルと `import_*`・
//!   settings は残す）→ enable。外した後・enable の前で落ちたら「空の蔵書で切」= 繋ぎ直せば済む（[`replace`]）
//! - `disable`: `enabled = 0`・outbox を空に（COMMIT）→ 置くの鍵を 1 度取って離す（確かめの済んだ rename が終わるのを待つ）。
//!   控えと置き場のファイルは残す。走っている最中の回（別の接続）は、書きのトランザクションの始め・tmp を書く直前・fsync の後・
//!   置くの鍵の下で `enabled` を読み直し、切なら以後を書かず置かずに off で終わる。`disable` から戻った後に置き場の log・pack・
//!   `devices/` は増えない。切の COMMIT と書き始めが重なると `tmp/<ID>/` に書きかけができうるが、置かずに消す（空の `tmp/<ID>/` は残ってよい）
//! - `preview`（繋ぐ前の下見）: 置き場の各 Mac の最新の pack（無ければ log を 1 番から記録の `last_seq` まで・上限 64 本。pack が出るまで log は片付けない = 始めた直後の Mac も数えられる）の件数・手元の件数・同じ DOI / PMID の文献の組（候補を返すだけ）・
//!   置き換えて繋ぐを選べない理由の符号
//! - 一覧（`lists`）: 重複の候補（同じ DOI / PMID・自動で統合しない）・上書きされた変更（その値に戻す = 項目を普段書く口で書く。
//!   戻すのは項目に書ける形の値だけ = 合わない値・戻す口の無い項目は理由の符号を返す）・
//!   止まった物（隔離・表に書けない物・飛ばした行。見るだけ）
//! - `status`: 最後に揃った時刻・繋がっている Mac・保留・上書きされた変更・重複の候補・飛ばした行・隔離・届いていない PDF
//!   （表にある添付で `Library/` の下に実体が無い数）・止まっている理由・自分の時計のずれ・待っているファイル（読めないままの
//!   `devices/<ID>.json` を含む）・読むだけか（と理由）・世代が変わったか・表示名
//! - 共有用に履歴を畳む・繋ぎ直す = [`compact`]
//!
//! # 既知の限界
//!
//! - 移行（import）を別の Mac でもう一度流すと重複になる・タグの統合と同時の付与がぶつかると付与が落ちる


pub mod access;
pub mod clock;
pub mod compact;
pub mod cycle;
mod engine;
mod files;
pub mod lists;
mod replace;
mod run;
pub mod wire;

pub use access::{edit_block, ensure_writable, readonly, set_device_name, set_readonly, EditBlock, EPOCH_LOCK_MSG, READONLY_MSG};
pub use compact::{
    compact, compact_with, rejoin, rejoin_preview, write_refused_reason, CompactHooks, CompactOptions, CompactReport, RejoinPreview, WRITE_REFUSED_HEAD,
    WRITE_REFUSED_TAIL,
};
pub use lists::{conflicts, dismiss_conflicts, duplicates, restore_conflict, stopped, ConflictRow, DupGroup, Stopped};
pub use run::{
    default_device_name, disable, enable, enable_mode, enabled, pack, preview, run, run_with, status, Counts, DupPair, EnableReport, Options, Preview,
    RunReport, Status, EPOCH_MOVED, PREVIEW_LOGS, RETRY_CHUNK,
};
pub use replace::{enable_replace, enable_replace_mode, ReplaceReport};
pub use wire::inside_library;

/// 試験だけが使う口（置き場が遅いとき・書いている間に同期をやめたときを再現する）
#[doc(hidden)]
pub mod testing {
    pub use super::files::{on_stage, StageHookGuard};
    pub use super::replace::hooks::{stop_after_remove, StopGuard};
}

/// 同期する蔵書の表（トリガーの検査に使う）
pub const SYNCED_TABLES: &[&str] = &[
    "items",
    "collections",
    "collection_items",
    "tags",
    "item_tags",
    "attachments",
    "annotations",
    "notes",
    "saved_searches",
];
