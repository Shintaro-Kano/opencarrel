/* OpenRef Capture — content script（popup と保存の工程 job.js が都度注入・activeTab）。
   役割は 2 つだけ: ①識別子（DOI/PMID）と PDF URL の抽出 ②ページ内 fetch での PDF 取得。
   書誌の組み立ては一切しない（PubMed/Crossref が正 = translator 不要の設計）。
   ページが自分について宣言した書誌メタ（evidence）は、識別子の無いページで connectd が Crossref の候補と照合する証拠にだけ使う
   （保存しない）。
   注入する側（popup・job.js）は pdfbytes.js（OpenRefShared）を先に注入する。 */
(function () {
  "use strict";
  // === true で見る（ページの id="__openRefCaptureLoaded" の要素は Window の named property として見え、真値になる）
  if (window.__openRefCaptureLoaded === true) return;
  window.__openRefCaptureLoaded = true;

  function meta(name) {
    var el = document.querySelector(
      'meta[name="' + name + '" i], meta[property="' + name + '" i]'
    );
    return el ? el.content : null;
  }

  /* 同名のメタ（name / property・大小無視）の値をすべて（文書の順・空は落とす） */
  function metas(name) {
    var els = document.querySelectorAll(
      'meta[name="' + name + '" i], meta[property="' + name + '" i]'
    );
    var out = [];
    for (var i = 0; i < els.length; i++) {
      var c = els[i] && typeof els[i].content === "string" ? els[i].content.trim() : "";
      if (c) out.push(c);
    }
    return out;
  }

  var cleanDoi = OpenRefShared.cleanDoi; // popup（J-STAGE の記事ページの citation_doi）と同じ規則

  /* ページが書いた URL の値を絶対 URL にする。基準は document.baseURI = <a href> の解決（a.href）とページ内 fetch の
     相対 URL の解決と同じ基準（<base href> があればそれ）。http(s) にならない値（javascript:・data:・解決できない値）は null。
     popup の拡張 fetch・chrome.tabs.create・「プロキシ経由で開く」は拡張のオリジンで解決するので、相対のまま渡さない */
  function httpUrl(v) {
    v = typeof v === "string" ? v.trim() : "";
    if (!v) return null; // 空白だけの値は new URL が基準の URL（= ページ自身）を返すので、ここで落とす
    try {
      var u = new URL(v, document.baseURI || location.href);
      return u.protocol === "http:" || u.protocol === "https:" ? u.href : null;
    } catch (e) {
      return null;
    }
  }

  var samePage = OpenRefShared.samePage; // 2 つの URL が同じページか（popup・保存の工程と同じ規則）

  /* u が http で、このページが https・ホスト名が同じ・どちらも既定のポートなら https にした URL。ほかはそのまま（null も）。
     ポートを書いた http の URL は、https にすると別のサービスを指しうる = 直さない */
  function sameHostHttps(u) {
    if (!u || location.protocol !== "https:") return u;
    try {
      var x = new URL(u);
      if (x.protocol !== "http:" || x.hostname !== location.hostname || x.port || location.port) return u;
      x.protocol = "https:";
      return x.href;
    } catch (e) {
      return u;
    }
  }

  /* 文書に埋め込まれた PDF（embed・object・iframe）の URL。**異なる URL がちょうど 1 種類**のときだけ（samePage = 断片 #view=FitH 等の
     違いは同じ PDF と数える）、0 か 2 種類以上なら null（どれが本体か決められない）。PDF と見るのは、パスが .pdf で終わる物と、
     embed・object で type が PDF の物。iframe の type は見ない（iframe に type の決まりは無い）・クエリの中の .pdf も見ない
     （/viewer.html?file=a.pdf は PDF を包む HTML のページ = 取っても PDF ではない）。ページ自身を指す値は採らない
     （ここへ来るのは HTML のページだけ。タブ自体が PDF なら所在は先に決まっている） */
  var PDF_TYPES = ["application/pdf", "application/x-pdf"];
  function embeddedPdfUrl() {
    var found = null;
    var els = document.querySelectorAll("embed[src], object[data], iframe[src]");
    for (var i = 0; i < els.length; i++) {
      var tag = els[i].tagName.toLowerCase();
      var u = sameHostHttps(httpUrl(els[i].getAttribute(tag === "object" ? "data" : "src")));
      if (!u || samePage(u, location.href)) continue;
      var type = tag === "iframe" ? "" : (els[i].getAttribute("type") || "").split(";")[0].trim().toLowerCase();
      if (PDF_TYPES.indexOf(type) < 0 && !/\.pdf$/i.test(new URL(u).pathname)) continue;
      if (!found) found = u;
      else if (!samePage(found, u)) return null;
    }
    return found;
  }

  /* 候補（未整形の DOI の列）の中に異なる DOI がちょうど 1 つならそれ（最初に出た表記）、0 か 2 つ以上なら null */
  function onlyDoi(list) {
    var seen = {};
    var first = null;
    var n = 0;
    for (var i = 0; i < list.length; i++) {
      var d = cleanDoi(list[i]);
      if (!d || seen[d.toLowerCase()]) continue;
      seen[d.toLowerCase()] = true;
      if (!first) first = d;
      n++;
    }
    return n === 1 ? first : null;
  }

  /* JSON-LD の論文: @type が ScholarlyArticle / MedicalScholarlyArticle の物が**ちょうど 1 つ**ならそれ、0 か 2 つ以上なら null
     （一覧ページは複数を持つ。Article・NewsArticle 等 = ブログ・ニュースの記事は数えない）。探すのは各 script の最上位・配列・@graph だけ
     （citation などの入れ子 = 参考文献の論文は数えない） */
  var LD_TYPES = ["ScholarlyArticle", "MedicalScholarlyArticle"];
  function ldArticle() {
    var found = [];
    function visit(node) {
      if (Array.isArray(node)) {
        node.forEach(visit);
        return;
      }
      if (!node || typeof node !== "object") return;
      var types = [].concat(node["@type"] || []).map(function (t) {
        return String(t).replace(/^.*[\/:]/, ""); // "schema:ScholarlyArticle"・"https://schema.org/ScholarlyArticle" も
      });
      if (types.some(function (t) { return LD_TYPES.indexOf(t) >= 0; })) found.push(node);
      if (Array.isArray(node["@graph"])) node["@graph"].forEach(visit);
    }
    var scripts = document.querySelectorAll('script[type="application/ld+json"]');
    for (var i = 0; i < scripts.length; i++) {
      try {
        visit(JSON.parse(scripts[i].textContent));
      } catch (e) { /* 壊れた JSON-LD は無いものとする */ }
    }
    return found.length === 1 ? found[0] : null;
  }

  /* ページが**自分について**宣言した書誌メタを、値ごとに出どころ（source）を付けて返す（無ければ null）。
     題名 = citation_title > dc.title > JSON-LD・著者（順の列）= citation_author > dc.creator > JSON-LD・
     日付 = citation_publication_date > citation_date > dc.date > JSON-LD datePublished・誌名 = citation_journal_title > prism.publicationName > JSON-LD isPartOf.name。
     citation_reference（参考文献）・本文・og:title・document.title は使わない（別の論文の題名で照合が通ってしまう） */
  function evidence() {
    var ld = ldArticle();
    function fromMeta(names, all) {
      for (var i = 0; i < names.length; i++) {
        var v = metas(names[i]);
        if (v.length) return { value: all ? v : v[0], source: names[i] };
      }
      return null;
    }
    function fromLd(v) {
      v = typeof v === "string" ? v.trim() : "";
      return v ? { value: v, source: "json-ld" } : null;
    }
    function ldAuthors() {
      var names = [].concat((ld && ld.author) || []).map(function (a) {
        if (typeof a === "string") return a.trim();
        if (!a || typeof a !== "object") return "";
        if (typeof a.familyName === "string" && a.familyName.trim()) {
          return a.familyName.trim() + (typeof a.givenName === "string" && a.givenName.trim() ? ", " + a.givenName.trim() : "");
        }
        return typeof a.name === "string" ? a.name.trim() : "";
      }).filter(Boolean);
      return names.length ? { value: names, source: "json-ld" } : null;
    }
    var ev = {
      title: fromMeta(["citation_title", "dc.title"]) || fromLd(ld && (ld.headline || ld.name)),
      authors: fromMeta(["citation_author", "dc.creator"], true) || ldAuthors(),
      date: fromMeta(["citation_publication_date", "citation_date", "dc.date"]) || fromLd(ld && ld.datePublished),
      journal: fromMeta(["citation_journal_title", "prism.publicationName"]) || fromLd(ld && ld.isPartOf && ld.isPartOf.name),
    };
    var out = null;
    Object.keys(ev).forEach(function (k) {
      if (ev[k]) (out = out || {})[k] = ev[k];
    });
    return out;
  }

  /* proxy = 大学プロキシの前置き（popup が openref-analyze に添える。無ければ今までどおり）。
     ホスト名で分岐するサイト規則（PubMed / PMC・医書.jp・ScienceDirect・J-STAGE・Wiley・Thieme）は、EZproxy のホスト名方式を戻した
     出版社のホスト名で見る。取得する URL（pdfUrl・pmcUrl・landingUrl）と url はプロキシのまま（user の session はそこにある） */
  function analyze(proxy) {
    var host = OpenRefShared.deproxifyHost(location.hostname, proxy);
    var doi =
      cleanDoi(meta("citation_doi")) ||
      cleanDoi(meta("dc.identifier")) ||
      cleanDoi(meta("prism.doi")) ||
      cleanDoi(meta("bepress_citation_doi"));
    var pmid = (meta("citation_pmid") || "").trim() || null;

    // URL の規則（PubMed の /<PMID>/・Atypon/Silverchair 系の /doi/…/10.x・医書.jp）は popup の URL だけの解析と同じ 1 つ（pdfbytes.js の urlIds）。
    // メタが無いときだけ使う
    var ids = OpenRefShared.urlIds(location.href, proxy);
    if (!pmid) pmid = ids.pmid;
    if (!doi) doi = ids.doi;
    // 確度の低い識別子（パスだけの DOI・doi.org リンク・本文冒頭）は、PDF の所在を決めた後に探す（パスの規則が pdfSource を見る。
    // 所在の規則は doi・pmid を見ない = 順番を入れ替えても所在は変わらない）

    var isPdf = document.contentType === "application/pdf";
    // pdfSource = PDF URL の出どころ（保存の工程が「本文から識別子を取る経路」に回すかの判断に使う = pdfbytes.js の shouldIngestPdf:
    // 識別子の無いページでは meta / self / embed 由来だけを論文本体とみなし、ページ上のリンク拾いは信用しない）
    // 相対 URL はページを基準に解決する。http(s) にならない値は宣言として採らず、後段（タブ自体・Atypon・リンク）へ落とす
    var pdfUrl = httpUrl(meta("citation_pdf_url"));
    // https のページが同じホスト名の http の URL を宣言していたら https に上げる（https のページからの http の fetch は mixed content で
    // 必ず落ちる。出版社名では分けない）。別のホスト・http のページの宣言はそのまま
    pdfUrl = sameHostHttps(pdfUrl);
    // HTML のページの宣言が自分自身を指す値（"#x"・"?"・自分のパス等）は採らない（pdfbytes.js の isPdfTab = pdfUrl === url が
    // HTML を PDF タブと見誤り、背景タブで同じ記事ページを開き直す）。タブ自体が PDF なら自分を指すのは正しいので、今までどおり meta
    if (pdfUrl && !isPdf && samePage(pdfUrl, location.href)) pdfUrl = null;
    var pdfSource = pdfUrl ? "meta" : null;
    if (!pdfUrl && isPdf) {
      pdfUrl = location.href;
      pdfSource = "self";
    }
    // Atypon 系: /doi/10.x → /doi/pdf/10.x
    if (!pdfUrl) {
      var mA = location.pathname.match(/^\/doi\/(?:full\/|abs\/|epdf\/)?(10\..+)$/);
      if (mA) {
        pdfUrl = location.origin + "/doi/pdf/" + mA[1] + "?download=true";
        pdfSource = "atypon";
      }
    }
    // Thieme: 論文ページの URL の DOI → ページ上のこの論文の PDF のリンク（言語の指定も含めてそのまま）、無ければ /products/ejournals/pdf/<DOI>.pdf
    // （pdfbytes.js の thiemePdfUrl。DOI の入口 /DOI/DOI?… は転送の途中なので組まない）
    if (!pdfUrl) {
      var thieme = OpenRefShared.thiemePdfUrl(location.href, proxy, function () {
        return Array.prototype.map.call(document.querySelectorAll("a[href]"), function (a) {
          return a.href;
        });
      });
      if (thieme) {
        pdfUrl = thieme;
        pdfSource = "thieme";
      }
    }
    // Wiley: 宣言された所在（meta・atypon）が閲覧用のページ /doi/pdf/・/doi/epdf/ なら PDF そのもの /doi/pdfdirect/ に替える（pdfbytes.js の wileyPdfUrl）
    if (pdfSource === "meta" || pdfSource === "atypon") pdfUrl = OpenRefShared.wileyPdfUrl(pdfUrl, proxy) || pdfUrl;
    // ScienceDirect: この論文の pdfft だけを採用（参考文献・合本・補遺を除外）。
    if (!pdfUrl && host === "www.sciencedirect.com") {
      var article = location.pathname.match(/^\/science\/article\/pii\/([A-Za-z0-9]+)\/?$/);
      if (article) {
        var pdfLink = Array.from(document.querySelectorAll("a[href]")).find(function (a) {
          try {
            var u = new URL(a.href, location.href);
            return u.origin === location.origin &&
              u.pathname === "/science/article/pii/" + article[1] + "/pdfft";
          } catch (e) { return false; }
        });
        if (pdfLink) {
          pdfUrl = pdfLink.href;
          pdfSource = "sciencedirect";
        }
      }
    }
    // ページに埋め込まれた PDF（embed・object・iframe）が 1 種類だけなら、それがこのページの見せている PDF
    if (!pdfUrl) {
      pdfUrl = embeddedPdfUrl();
      if (pdfUrl) pdfSource = "embed";
    }
    // 明示的な PDF リンク（ページ上の先頭 1 件。検索結果ページでは無関係な論文になり得る）
    if (!pdfUrl) {
      var links = Array.prototype.slice.call(document.querySelectorAll("a[href]"));
      // a.href は DOM が解決済みの絶対 URL。javascript: 等の http(s) でないリンクは採らない
      var hit = links.find(function (a) {
        return httpUrl(a.href) && OpenRefShared.looksLikePdfUrl(a.href); // popup の URL だけの解析と同じ規則
      });
      if (hit) {
        pdfUrl = hit.href;
        pdfSource = "link";
      }
    }

    // 埋め込みの PDF を見せるページで、URL のパス全体が DOI（/<DOI>・/https://doi.org/<DOI>）ならそれ（pdfbytes.js の pathDoi）。
    // メタと URL の規則に識別子が無いときだけ・ほかの種類のページのパスは見ない（転送や確認の途中のページを論文と取り違えない）
    if (!doi && !pmid && pdfSource === "embed") doi = OpenRefShared.pathDoi(location.href);
    // 以下の 2 つ（doi.org リンク・本文冒頭）は確度が低い: 目次・参考文献欄の DOI でもありうる。
    // ページ中の**異なる DOI がちょうど 1 つ**（cleanDoi の後・大小無視）のときだけ採り、2 つ以上なら採らない
    // （目次・参考文献欄の DOI を自分の DOI と取り違えない = 迷ったら識別子なし。識別子なしの扱いは保存の工程 job.js の既存の経路）
    // doi.org リンク
    if (!doi) {
      var doiLinks = Array.prototype.slice.call(document.querySelectorAll('a[href*="doi.org/10."]'));
      doi = onlyDoi(doiLinks.map(function (a) {
        var ma = a.href.match(/doi\.org\/(10\.[^\s?#]+)/);
        return ma ? OpenRefShared.safeDecode(ma[1]) : null;
      }));
    }
    // 最終手段: 本文冒頭から DOI
    if (!doi && !pmid && document.body) {
      doi = onlyDoi(document.body.innerText
        .slice(0, 30000)
        .match(/\b10\.\d{4,9}\/[-._;()/:A-Za-z0-9]+/g) || []);
    }

    // 参考文献欄の PMC リンクは使わず、当該 PMID の full-text links だけを使う。
    // リンクのホストは戻さない（プロキシが書き換えた PMC のリンクは保存の工程の PMC 本文経由の照合 = pmcLinkFor に合わないので使わない = 従来どおり）
    // 持つのは正準の URL（pdfbytes.js の pmcLinkFor = 保存の工程が開く前の照合と同じ 1 つ。クエリ・断片は落とす）
    var pmcUrl = null;
    if (host === "pubmed.ncbi.nlm.nih.gov" && pmid &&
        location.pathname === "/" + pmid + "/") {
      var fullText = document.querySelectorAll(".full-text-links-list a[href]");
      for (var i = 0; i < fullText.length && !pmcUrl; i++) pmcUrl = OpenRefShared.pmcLinkFor(fullText[i].href, pmid);
    }

    var title =
      meta("citation_title") || meta("og:title") || (document.title || "").trim() || null;

    return {
      doi: doi,
      pmid: pmid,
      pdfUrl: pdfUrl,
      pdfSource: pdfSource,
      pmcUrl: pmcUrl,
      title: title,
      url: location.href,
      // J-STAGE の PDF（…/_pdf/-char/ja）なら記事ページの URL。DOI はそこにだけあり、popup が引く（fillFromJstageArticle）
      landingUrl: OpenRefShared.jstageArticleUrl(location.href, proxy),
      // タブ自体が PDF（Chrome の PDF ビューアの文書も application/pdf = Chrome for Testing 156 で注入できた・pdf.js 系ビューアも）
      isPdf: isPdf,
      // ページが自分について宣言した書誌メタ（照合の証拠だけ・保存しない）。popup が /capture/save に添える
      evidence: evidence(),
    };
  }

  /* PDF の代わりに HTML が返ったときの「1 回だけ」の追従先（背景タブ経路からの要求時のみ使う）:
     meta refresh があればその先。無ければ、文書中の **同一オリジンでパスが .pdf で終わる URL**
     （a / iframe / embed / object / citation_pdf_url）が **ちょうど 1 つ**のときだけそれ。
     ホスト名の ".pdf" やクエリだけの ".pdf"、別オリジン（補遺配信ホスト等）は数えない。
     ScienceDirect の pdfft → pdf.sciencedirectassets.com 署名 URL の中継ページは meta refresh で拾う
     （出版社名で分岐しない汎用規則）。meta refresh の規則は pdfbytes.js（background.js と共有）。 */
  function nextPdfUrlFromHtml(html, base) {
    var doc = new DOMParser().parseFromString(html, "text/html");
    var r = OpenRefShared.metaRefreshUrlInDoc(doc, base);
    if (r) return r;
    var origin;
    try {
      origin = new URL(base).origin;
    } catch (e) {
      return null;
    }
    var urls = {};
    var n = 0;
    function add(u) {
      if (!u) return;
      var parsed;
      try {
        parsed = new URL(u, base);
      } catch (e) {
        return;
      }
      if (parsed.origin !== origin) return;
      if (!/\.pdf$/i.test(parsed.pathname)) return;
      if (!urls[parsed.href]) {
        urls[parsed.href] = true;
        n++;
      }
    }
    var c = doc.querySelector('meta[name="citation_pdf_url" i]');
    if (c) add(c.getAttribute("content"));
    var els = doc.querySelectorAll("a[href], iframe[src], embed[src], object[data]");
    for (var i = 0; i < els.length; i++) {
      add(els[i].getAttribute("href") || els[i].getAttribute("src") || els[i].getAttribute("data"));
    }
    return n === 1 ? Object.keys(urls)[0] : null;
  }

  /* ページ内 fetch = ユーザーの認証済み session・正しい referrer が乗る。
     purchase/購読済みの paywall PDF はこの経路でのみ取れる。
     `follow` が真のとき（保存の工程 job.js の fetchPdfViaTabThenBg = 背景タブ経路と PDF タブ経由の取り直し）だけ、HTML が返ったら
     nextPdfUrlFromHtml の先へ **1 回だけ** 追従する（論文ページでの最初の取得 = fetchPdfBytes は追従しない）。
     PDF でない応答の Error には `html = true` を付ける（保存の工程が「PDF タブで開いて取り直す」経路に回す目印）。
     失敗の Error には HTTP の状態（`httpStatus`）と転送の着き先（`url`）も付ける（保存の工程の失敗の分類が使う。401・ログイン画面の URL）。
     応答ヘッダに確認ページ（bot 対策）の印があれば `challenge = true` も付ける（pdfbytes.js の challengeHeaders・分類だけに使う）。
     本体は stream で読み、届くたびに onBytes(届いた量, 全体の量) を呼ぶ（pdfbytes.js の readBody）。上限（MAX_PDF_BYTES）を超える PDF は
     印 tooLarge の Error。戻り値 = PDF のバイト列（Uint8Array）。signal = 保存の工程が Port を切ったら
     止める（進まない時間・全体の上限・中断を決めるのは service worker の側 = job.js の portFetch。止めた後に答えは返さない）。
     fetch() 自体が reject した（ネットワーク・CORS の拒否 = 応答を 1 つも見ていない）ときは `noResponse = true` を付ける
     （保存の工程が「宣言 URL を読込として開き直す」経路に回す目印 = job.js の navRetryable。宣言 URL が CORS ヘッダの無い別オリジンの
     署名付き URL へ転送する型は、同一オリジンの URL でも転送先で拒否される）。止めた取得（abort）と、HTML を受けた後の 1 回の追従
     （hopped）の reject には付けない（応答を見た後 = 今までどおり） */
  function noResponse(e, hopped) {
    if (!hopped && e && typeof e === "object") e.noResponse = true;
    return e;
  }
  async function fetchPdfInPage(url, follow, hopped, signal, onBytes) {
    var r;
    try {
      r = await fetch(url, { credentials: "include", signal: signal });
    } catch (e) {
      // 別オリジンの配信先が `Access-Control-Allow-Origin: *`（署名付き URL 等・Cookie 不要）だと
      // include は CORS で拒否される（TypeError）→ Cookie なしで取り直す（止められた取得はやり直さない）
      if (signal && signal.aborted) throw e;
      if (new URL(url, location.href).origin === location.origin) throw noResponse(e, hopped);
      try {
        r = await fetch(url, { credentials: "omit", signal: signal });
      } catch (e2) {
        if (signal && signal.aborted) throw e2;
        throw noResponse(e2, hopped);
      }
    }
    if (!r.ok) {
      var he = new Error("HTTP " + r.status);
      he.httpStatus = r.status;
      he.url = r.url || url;
      he.challenge = OpenRefShared.challengeHeaders(r.headers);
      throw he;
    }
    var b = await OpenRefShared.readBody(r, onBytes, OpenRefShared.MAX_PDF_BYTES);
    if (!OpenRefShared.isPdfBytes(b)) { // %PDF の判定は拡張 fetch（background.js）と同じ 1 つ（pdfbytes.js）
      if (follow && !hopped) {
        var html = new TextDecoder().decode(b.subarray(0, OpenRefShared.HTML_PEEK_BYTES));
        var next = nextPdfUrlFromHtml(html, r.url || url);
        if (next && next !== url) return fetchPdfInPage(next, true, true, signal, onBytes);
      }
      var err = new Error(
        "PDF ではない応答（" + b.length + " bytes・HTML の可能性" + (hopped ? "・中継先も HTML" : "") + "）"
      );
      err.html = true;
      err.url = r.url || url;
      err.challenge = OpenRefShared.challengeHeaders(r.headers); // AWS WAF の確認ページは 202 + HTML で返る
      throw err;
    }
    return b;
  }

  /* このタブ自体が PDF で、取る URL がこのタブのページなら、まずブラウザの HTTP キャッシュから読む（ネットへ出ない）。
     いま画面に出ている PDF のバイト列をそのまま使える = 一度きり・期限つきの署名 URL（取り直すと切れている）や、
     確認ページ・proof-of-work をもう一度踏む取り直しを避ける。
     `only-if-cached` は `mode: "same-origin"` のときだけ使える。採るのは 200 で、先頭が %PDF・末尾 1 KB に %%EOF がある物だけ
     （範囲要求の 206 や、途中で切れた控えは採らない）。キャッシュに無い（TypeError）・ほかの応答は null = 今までどおりネットから取る
     （ここで失敗にはしない）。控えが上限（MAX_PDF_BYTES）を超えたら、ネットへ取り直さず tooLarge の Error を投げ直す（同じ大きさの物を
     もう一度取らない）。HTML のページ・別のページの URL では試さない。戻り値 = バイト列（Uint8Array）か null */
  var EOF_MARK = [0x25, 0x25, 0x45, 0x4f, 0x46]; // "%%EOF"
  function endsLikePdf(b) {
    for (var i = b.length - EOF_MARK.length; i >= Math.max(0, b.length - 1024); i--) {
      if (EOF_MARK.every(function (c, k) { return b[i + k] === c; })) return true;
    }
    return false;
  }
  async function cachedTabPdf(url) {
    if (!samePage(url, location.href) || document.contentType !== "application/pdf") return null;
    var b;
    try {
      var r = await fetch(url, { credentials: "include", cache: "only-if-cached", mode: "same-origin" });
      if (r.status !== 200) return null;
      b = await OpenRefShared.readBody(r, null, OpenRefShared.MAX_PDF_BYTES);
    } catch (e) {
      if (e && e.tooLarge) throw e;
      return null;
    }
    return OpenRefShared.isPdfBytes(b) && endsLikePdf(b) ? b : null;
  }

  chrome.runtime.onMessage.addListener(function (msg, _sender, sendResponse) {
    if (msg && msg.type === "openref-analyze") {
      try {
        sendResponse({ ok: true, data: analyze(msg.proxy) });
      } catch (e) {
        sendResponse({ ok: false, error: String(e) });
      }
      return false;
    }
    if (msg && msg.type === "openref-refresh-url") {
      // 中継ページ（linkinghub.elsevier.com 等）の meta refresh の飛び先。保存の工程の背景タブ経路が着地を待つのに使う
      // （規則は取得した HTML への追従と同じ = pdfbytes.js。delay > 10 秒のセッション期限タイマーを中継と誤認しない）
      try {
        sendResponse({ ok: true, url: OpenRefShared.metaRefreshUrlInDoc(document, location.href) });
      } catch (e) {
        sendResponse({ ok: false, error: String(e) });
      }
      return false;
    }
    return false;
  });

  /* PDF の取得（openref-fetch-pdf）は、保存の工程（service worker）が chrome.tabs.connect で開いた Port で受ける（content script から
     始める経路は無い）。応答ヘッダが届いた時と本体が届くたびに {type: "progress", received, total} を返す（PROGRESS_EVERY_MS に 1 回まで・
     応答ヘッダの到着は必ず）。取れたら PDF を分けて渡す（1 通に入れると Chrome の 1 通の上限を超える大きさがある）:
     {type: "begin", size} → 工程の {type: "next"} → {type: "chunk", data}（base64・PORT_CHUNK_BYTES ずつ）→ next → … → 送り終えたら
     {type: "result", ok: true, cached?}。次の chunk は工程の next を受けてから送る（timer で間を空けない = 背景タブの timer は間引かれる）。
     失敗は 1 通の {type: "result", ok: false, error, html, httpStatus, url, challenge, noResponse, tooLarge}。
     受け渡しの送信が投げたら、失敗の result を 1 回だけ試してから Port を切って取得を止める（工程を進まない時間まで待たせない）。
     工程が Port を切ったら（進まない・上限・中断）取得を止め、next の待ちも解く（本体を抱えたまま残らない）。1 つの Port で取るのは 1 回だけ */
  var PROGRESS_EVERY_MS = 500;
  function fetchAnswer(url, follow, signal, onBytes) {
    // cached = ブラウザの HTTP キャッシュから読んだ（cachedTabPdf）。保存の工程が経路の文に出す
    return cachedTabPdf(url)
      .then(function (c) {
        return c ? { ok: true, bytes: c, cached: true } : fetchPdfInPage(url, follow, false, signal, onBytes).then(function (b) { return { ok: true, bytes: b }; });
      })
      .catch(function (e) {
        return { ok: false, error: String(e), html: !!e.html, httpStatus: e.httpStatus || 0, url: e.url || null, challenge: !!e.challenge, noResponse: !!e.noResponse,
          tooLarge: !!e.tooLarge };
      });
  }
  chrome.runtime.onConnect.addListener(function (port) {
    if (!port || port.name !== OpenRefShared.FETCH_PORT) return;
    var ctl = new AbortController();
    var closed = false;
    var started = false;
    var waiting = null; // next を待つ間の解決関数（true = next が来た・false = 切れた）
    var asked = false; // 待つ前に届いた next
    var begun = false; // begin を送った（これより前の next は数えない）
    var post = function (m) {
      if (closed) return;
      try {
        port.postMessage(m);
      } catch (e) {
        closed = true; // 工程の側が先に切った
      }
    };
    var release = function (ok) {
      var w = waiting;
      waiting = null;
      if (w) w(ok);
    };
    // 受け渡しの失敗: 失敗の result を 1 回だけじかに試し（post を通さない = 先に閉じていても試す）、Port を切って取得を止める
    var fail = function (e) {
      closed = true;
      try {
        port.postMessage({ type: "result", ok: false, error: "PDF をタブから渡せませんでした（" + String((e && e.message) || e) + "）" });
      } catch (e2) { /* 送れない = 切るだけ */ }
      try {
        port.disconnect();
      } catch (e3) { /* 既に切れている */ }
      ctl.abort();
      release(false);
    };
    // 受け渡しの送信（begin・chunk・送り終えた result）。投げたら fail
    var send = function (m) {
      if (closed) return false;
      try {
        port.postMessage(m);
        return true;
      } catch (e) {
        fail(e);
        return false;
      }
    };
    var nextAsked = function () {
      if (closed) return Promise.resolve(false);
      if (asked) {
        asked = false;
        return Promise.resolve(true);
      }
      return new Promise(function (resolve) { waiting = resolve; });
    };
    var handOver = async function (res) {
      try {
        var b = res.bytes;
        var size = OpenRefShared.PORT_CHUNK_BYTES;
        begun = true;
        if (!send({ type: "begin", size: b.length })) return;
        for (var at = 0; at < b.length; at += size) {
          if (!(await nextAsked())) return;
          if (!send({ type: "chunk", data: OpenRefShared.bytesToB64(b.subarray(at, at + size)) })) return;
        }
        if (!(await nextAsked())) return;
        send(res.cached ? { type: "result", ok: true, cached: true } : { type: "result", ok: true });
      } catch (e) {
        if (!closed) fail(e);
      }
    };
    port.onDisconnect.addListener(function () {
      closed = true;
      ctl.abort();
      release(false);
    });
    port.onMessage.addListener(function (msg) {
      if (!msg) return;
      if (msg.type === "next") {
        if (waiting) release(true);
        else if (begun) asked = true;
        return;
      }
      if (started || msg.type !== "openref-fetch-pdf") return;
      started = true;
      var last = -Infinity;
      var onBytes = function (received, total) {
        var now = Date.now();
        if (received > 0 && now - last < PROGRESS_EVERY_MS) return;
        last = now;
        post({ type: "progress", received: received, total: total });
      };
      fetchAnswer(msg.url, !!msg.follow, ctl.signal, onBytes).then(function (res) {
        if (res.ok) return handOver(res);
        post(Object.assign({ type: "result" }, res));
      });
    });
  });
})();
