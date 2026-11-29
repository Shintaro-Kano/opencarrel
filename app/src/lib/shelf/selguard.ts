// 本棚の読み手の文字選択の守り = pdf.js 本家 web/text_layer_builder.js の #bindMouse と selectionchange の移植（非 Firefox の分岐）。
// span は絶対配置で隙間だらけ。隙間（行間・語間・余白）でのヒットは文字の層のインライン内容（<br> の行箱）へ落ち、選択の端が
// ポインタと無関係な場所へ跳ぶ。.endOfContent（pdf_viewer.css: span の下・選択中はページ全面）を「動いている側の端 span の隣」へ
// 動かし、隙間でのヒットを端に吸着させる。加えて PdfViewer と同じく、始点も守る: .endOfContent を常にページ全面に敷き
// （ShelfViewer の CSS）、隙間で押したら最寄りの span の手前 / 直後へ先に動かす（本家のままだと、隙間で押した始点が <br> の DOM 位置 =
// 何行も離れた所に置かれる。WKWebView で確かめた）。PdfViewer の版の残り（自前の選択帯・本文だけのコピー）は注釈と柱の表に
// 結び付いている = 移さない（2026-11-28）。
// コピー: 本家と同じく text/plain だけを置く（WebKit の既定は HTML も置く = 透明の文字色が貼り付け先へ移る）。
export class SelectionGuard {
  #layers = new Map<HTMLElement, HTMLElement>();
  /** 層ごとの span の箱（層の左上からの px・最初に隙間で押したときに測る） */
  #boxes = new WeakMap<HTMLElement, { el: HTMLElement; l: number; t: number; r: number; b: number }[]>();
  #ac: AbortController | null = null;
  #prev: Range | null = null;
  #down = false;
  /** ドラッグ中に選択の動く端が最後にいた層の中の位置（ページの外へ出たら、ここへ戻す） */
  #good: { node: Node; offset: number } | null = null;
  #active: () => boolean;

  /** active = この読み手が前面か（隠れているタブの読み手は選択に触らない・コピーを奪わない） */
  constructor(active: () => boolean) {
    this.#active = active;
  }

  /** document / window の聞き手は最初の文字の層で付ける（文字の無い本は何も付けない） */
  #listen() {
    if (this.#ac) return;
    this.#ac = new AbortController();
    const signal = this.#ac.signal;
    document.addEventListener("pointerdown", () => (this.#down = true), { signal });
    const release = () => {
      this.#down = false;
      this.#good = null;
      this.#resetAll();
    };
    document.addEventListener("pointerup", release, { signal });
    window.addEventListener("blur", release, { signal });
    document.addEventListener("keyup", () => !this.#down && this.#resetAll(), { signal });
    document.addEventListener("selectionchange", () => this.#onChange(), { signal });
    document.addEventListener("copy", (e) => this.#onCopy(e), { signal });
  }

  /** 描いた文字の層に守りを付ける（層の末尾に .endOfContent） */
  attach(layer: HTMLElement) {
    this.#listen();
    const end = document.createElement("div");
    end.className = "endOfContent";
    layer.append(end);
    layer.addEventListener("mousedown", () => layer.classList.add("selecting"));
    // 隙間で押した: mousedown の既定の動作（caret を置く）より先に .endOfContent を最寄りの span の隣へ
    layer.addEventListener("pointerdown", (e) => {
      if (e.target === end && e.isPrimary && e.button === 0) this.#nearest(layer, end, e.clientX, e.clientY);
    });
    this.#layers.set(layer, end);
  }

  /** 守っている層の数（試験と診断用） */
  get size() {
    return this.#layers.size;
  }

  /** ページを捨てた（層は DOM から外れる） */
  forget(layer: HTMLElement) {
    this.#layers.delete(layer);
  }

  destroy() {
    this.#ac?.abort();
    this.#ac = null;
    this.#layers.clear();
    this.#prev = null;
  }

  /** ポインタに最も近い span（同じ行の帯を先に・次に距離）の手前（左 / 上）か直後（右 / 下）へ end を移す（PdfViewer.placeGuardNearest と同じ規則） */
  #nearest(layer: HTMLElement, end: HTMLElement, cx: number, cy: number) {
    const tr = layer.getBoundingClientRect();
    let boxes = this.#boxes.get(layer);
    if (!boxes) {
      boxes = [];
      for (const el of layer.querySelectorAll<HTMLElement>(":scope > span")) {
        if (!el.textContent) continue;
        const r = el.getBoundingClientRect();
        if (r.width <= 0 || r.height <= 0) continue;
        boxes.push({ el, l: r.left - tr.left, t: r.top - tr.top, r: r.right - tr.left, b: r.bottom - tr.top });
      }
      this.#boxes.set(layer, boxes);
    }
    const x = cx - tr.left;
    const y = cy - tr.top;
    let best: (typeof boxes)[number] | null = null;
    let bestDy = Infinity;
    let bestDx = Infinity;
    for (const s of boxes) {
      const dy = Math.max(s.t - y, y - s.b, 0);
      const dx = Math.max(s.l - x, x - s.r, 0);
      if (dy < bestDy - 0.5 || (Math.abs(dy - bestDy) <= 0.5 && dx < bestDx)) {
        best = s;
        bestDy = dy;
        bestDx = dx;
      }
    }
    if (!best?.el.parentNode) return;
    const before = bestDx > 0 ? x < best.l : y < best.t;
    best.el.parentNode.insertBefore(end, before ? best.el : best.el.nextSibling);
  }

  #reset(layer: HTMLElement, end: HTMLElement) {
    layer.append(end);
    end.style.width = "";
    end.style.height = "";
    end.style.userSelect = "";
    end.style.webkitUserSelect = "";
    layer.classList.remove("selecting");
  }

  #resetAll() {
    for (const [layer, end] of this.#layers) this.#reset(layer, end);
  }

  #onChange() {
    if (!this.#active()) return;
    const sel = document.getSelection();
    if (!sel || sel.rangeCount === 0) {
      this.#resetAll();
      this.#prev = null;
      return;
    }
    const hit = new Set<HTMLElement>();
    for (let i = 0; i < sel.rangeCount; i++) {
      const r = sel.getRangeAt(i);
      for (const layer of this.#layers.keys()) if (!hit.has(layer) && r.intersectsNode(layer)) hit.add(layer);
    }
    for (const [layer, end] of this.#layers) {
      if (hit.has(layer)) layer.classList.add("selecting");
      else this.#reset(layer, end);
    }
    // ドラッグがページの外（枠の外の灰色・ページの間）へ出た: 動く端を最後に層の中にいた位置へ戻す（Preview と同じく、行末の先へ
    // 抜けても行で止まる）。WebKit は外の点をページの枠の子の位置に置く = 戻さないとページの終わりまで選ぶ
    const inLayer = (n: Node | null) => {
      const el = n && (n.nodeType === Node.ELEMENT_NODE ? (n as Element) : n.parentElement);
      const l = el?.closest(".textLayer") as HTMLElement | null;
      return !!l && this.#layers.has(l);
    };
    if (this.#down && !sel.isCollapsed && inLayer(sel.anchorNode)) {
      if (inLayer(sel.focusNode)) this.#good = { node: sel.focusNode!, offset: sel.focusOffset };
      else if (this.#good?.node.isConnected) {
        try {
          sel.extend(this.#good.node, this.#good.offset); // もう 1 度 selectionchange が来る（そのときは層の中 = ここを通らない）
          return;
        } catch {
          this.#good = null;
        }
      }
    }
    const range = sel.getRangeAt(0);
    if (range.collapsed) {
      // mousedown の直後（caret）: 動かさない（PdfViewer と同じ）。caret が span の先頭（offset 0）のとき本家の規則は前の span の後ろへ
      // .endOfContent を動かし、最初の mousemove が隙間に入ると選択がページの先頭まで伸びた（WKWebView・和文の OCR の本で確かめた）
      this.#prev = range.cloneRange();
      return;
    }
    let modifyStart = false;
    if (this.#prev) {
      try {
        modifyStart =
          range.compareBoundaryPoints(Range.END_TO_END, this.#prev) === 0 ||
          range.compareBoundaryPoints(Range.START_TO_END, this.#prev) === 0;
      } catch {
        modifyStart = false; // 前の Range の節が外れた（ページを捨てた）= 終わりの側が動いた扱い
      }
    }
    let anchor: Node | null = modifyStart ? range.startContainer : range.endContainer;
    if (anchor.nodeType === Node.TEXT_NODE) anchor = anchor.parentNode;
    if (anchor && !modifyStart && range.endOffset === 0) {
      // 端が節の先頭（= 直前の節の末尾と等価）: 直前の「子を持つ」節まで戻る（.endOfContent 自身や <br> を飛ばす）
      do {
        while (anchor && !anchor.previousSibling) anchor = anchor.parentNode;
        anchor = anchor ? anchor.previousSibling : null;
      } while (anchor && !anchor.childNodes.length);
    }
    const layer = anchor instanceof Element ? (anchor.parentElement?.closest(".textLayer") as HTMLElement | null) : null;
    const end = layer ? this.#layers.get(layer) : undefined;
    if (layer && end && anchor?.parentNode) {
      end.style.width = layer.style.width; // TextLayer が付けた寸法（ページ全面）
      end.style.height = layer.style.height;
      end.style.userSelect = "text";
      end.style.webkitUserSelect = "text";
      anchor.parentNode.insertBefore(end, modifyStart ? anchor : anchor.nextSibling);
    }
    this.#prev = range.cloneRange();
  }

  #onCopy(e: ClipboardEvent) {
    if (!this.#active() || !e.clipboardData) return;
    const sel = document.getSelection();
    if (!sel || sel.rangeCount === 0 || sel.isCollapsed) return;
    const r = sel.getRangeAt(0);
    let ours = false;
    for (const layer of this.#layers.keys()) if (r.intersectsNode(layer)) ours = true;
    if (!ours) return; // 入力欄・検索の一覧などの選択は既定のまま
    e.clipboardData.setData("text/plain", sel.toString().replace(/\u0000/g, ""));
    e.preventDefault();
  }
}
