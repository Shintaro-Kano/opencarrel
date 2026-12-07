// pdf.js の文字の層の部品 = 文献の読み手（PdfViewer）と本棚の読み手（shelf/ShelfViewer）が共に通る 3 つ。
// PdfViewer と本棚の読み手が同じ物を使う（片方だけ直す事故を防ぐ）:
//   - readTextContent: WKWebView の JSC は ReadableStream の async iteration を持たない = page.getTextContent() が全ページ throw する
//   - calibrateTextLayer: WebKit の DOM と canvas が別の代替フォントを引く = span の幅を PDF の字送りへ引き直す（無いと選択の端が行の中でずれる）
//   - glyphMeasure: item の中の文字境界を実グリフ幅の比で按分する（fragmentRects に渡す・ヒットや帯の横ずれを断つ）
import type { PDFPageProxy } from "pdfjs-dist";
import type { TextContent } from "pdfjs-dist/types/src/display/api";
import { applyReadingOrder, type GeomIndex } from "./util";

/** WKWebView(JSC) は ReadableStream の async iteration（for await...of）を実装しない。
   そのため pdf.js v6 の page.getTextContent() は内部の for await で全ページ throw する。
   streamTextContent() の getReader() を手動 pump し getTextContent と同一構造を組み立てて回避する。
   items は読み順へ並べ替える（applyReadingOrder = 全消費者が同じ順序を共有する単一適用点） */
export async function readTextContent(page: PDFPageProxy): Promise<TextContent> {
  const stream = page.streamTextContent({
    includeMarkedContent: false,
    disableNormalization: false,
  });
  const reader = stream.getReader();
  const textContent: TextContent = { items: [], styles: Object.create(null), lang: null };
  for (;;) {
    const { value, done } = await reader.read();
    if (done) break;
    textContent.lang ??= value.lang;
    Object.assign(textContent.styles, value.styles);
    if (value.items) textContent.items.push(...value.items);
  }
  applyReadingOrder(page, textContent);
  return textContent;
}

/** テキスト層 span の実レイアウト幅を item の実字送り（fa）へ一致させる。
   真因（実測）: pdf.js は span 幅を「canvas measureText で測った幅 × --scale-x」で合わせるが、
   WebKit では DOM の総称 family（"serif" 等 = pdf.js の標準フォント代替）と canvas が解決する
   フォントが別物になる（実測: DOM 698.9px vs canvas 591.8px = +18%。canvas "serif" は Times 相当）。
   結果 span 箱が実描画より 18% 広がり、ブラウザの文字当たり判定＝手動選択の起点/終点が
   行内で最大 8 文字ずれる（長い行ほど大きい）。埋込フォントが載る PDF では起きず、
   標準フォント代替の PDF でだけ出るため「特定の論文だけ」に見えていた。
   対策: span の実レイアウト幅（offsetWidth = transform 非適用）を読み、--scale-x を
   fa / 実レイアウト幅 に引き直す。span 箱と内部の文字位置が canvas 実描画（= item 幾何）に一致し、
   当たり判定・native 選択・コピー範囲がすべて実描画基準になる。 */
export function calibrateTextLayer(textLayer: HTMLElement, geom: GeomIndex) {
  const spans = textLayer.querySelectorAll<HTMLElement>("span");
  if (!spans.length || spans.length !== geom.items.length) return; // 対応が取れないなら触らない
  for (let i = 0; i < spans.length; i++) {
    if (spans[i].textContent !== geom.items[i].str) return; // 順序ずれ検出時も触らない（安全側）
  }
  const widths: number[] = [];
  for (let i = 0; i < spans.length; i++) widths.push(spans[i].offsetWidth); // 読みを一括（reflow 1 回）
  for (let i = 0; i < spans.length; i++) {
    const fa = geom.items[i].fa;
    if (widths[i] > 0 && fa > 0) spans[i].style.setProperty("--scale-x", String(fa / widths[i]));
  }
}

// 実グリフ幅測定用のオフスクリーン canvas ctx。全 viewer インスタンスで 1 個を遅延生成し再利用する
// （矩形ごとに canvas を作らない）。fragmentRects/advanceOffset に MeasureFn として渡す。
// 使うのは相対比 measure(prefix)/measure(whole) のみなので、測定フォントと埋込フォントの絶対字送り差・
// font-load タイミングの揺れを構造的に受けない（字形プロポーションは概ねフォント間で保存される）。
// styles 不在（font 無し）や fh<=0 のときは 0 を返し、advanceOffset 側で等分近似へフォールバックさせる。
let measureCtx: CanvasRenderingContext2D | null = null;
export function glyphMeasure(it: { font?: string; fh: number }, str: string): number {
  if (!it.font || it.fh <= 0) return 0;
  if (measureCtx === null) measureCtx = document.createElement("canvas").getContext("2d");
  if (!measureCtx) return 0;
  measureCtx.font = `${it.fh}px ${it.font}`;
  return measureCtx.measureText(str).width;
}
