// ---- UT99 help: rebuild PG's help HTML as plain elements ---------------------
//
// The help is a snapshot of the website's /launcher page, checked against the
// signed manifest by the backend. It is still never inserted as HTML: the text
// is parsed into an inert document (DOMParser runs no script and loads
// nothing), and every element the tab shows is created here, fresh, with only
// the attributes set below. No attribute is ever copied from the snapshot, so
// handlers, styles and the launcher's own data-* actions cannot come through.
//
// No imports on purpose: this file is loaded alone into a browser to check it
// against hostile input.

// Kept with their children.
const BLOCK_TAGS = new Set(["h2", "h3", "p", "ul", "ol", "li", "table", "thead", "tbody", "tr", "th", "td"]);
const INLINE_TAGS = new Set(["code", "kbd", "strong", "em", "br"]);
// Not ours, but only formatting: their text is kept, the element is not.
const INLINE_UNKNOWN = new Set([
  "span", "b", "i", "u", "s", "small", "sub", "sup", "abbr", "mark", "del", "ins", "q", "cite",
  "time", "var", "samp", "dfn", "bdi", "bdo", "font", "label", "big", "tt", "strike", "nobr",
]);
// Deeper than this is dropped: the real page nests six levels at most.
const MAX_DEPTH = 32;
export const HELP_ID_PREFIX = "ut99-help-";
const ID_SHAPE = /^[A-Za-z0-9_-]{1,100}$/;

export interface HelpHeading {
  id: string;
  level: 2 | 3;
  text: string;
}

export interface HelpContent {
  content: DocumentFragment;
  headings: HelpHeading[];
}

// The id a heading of the snapshot gets in the tab, or null for one we do not
// take (a strange shape, or a second heading with the same id).
function headingIds(source: Document): Map<Element, string> {
  const ids = new Map<Element, string>();
  const taken = new Set<string>();
  source.body.querySelectorAll("h2[id], h3[id]").forEach((h) => {
    const id = h.getAttribute("id") ?? "";
    if (!ID_SHAPE.test(id) || taken.has(id)) return;
    taken.add(id);
    ids.set(h, HELP_ID_PREFIX + id);
  });
  return ids;
}

// An https URL as the opener will get it, or null.
function httpsUrl(href: string): string | null {
  try {
    const url = new URL(href);
    return url.protocol === "https:" && url.hostname !== "" ? url.href : null;
  } catch {
    return null;
  }
}

export function buildHelp(html: string, doc: Document = document): HelpContent {
  const source = new DOMParser().parseFromString(html, "text/html");
  const ids = headingIds(source);
  const targets = new Set(ids.values());
  const headings: HelpHeading[] = [];
  const content = doc.createDocumentFragment();

  // The tab's own target for "#fragment", or null when no heading has it.
  const fragmentTarget = (href: string): string | null => {
    const id = HELP_ID_PREFIX + href.slice(1);
    return href.startsWith("#") && ID_SHAPE.test(href.slice(1)) && targets.has(id) ? id : null;
  };

  const copyChildren = (from: Node, to: Node, depth: number, inLink: boolean): void => {
    from.childNodes.forEach((child) => copy(child, to, depth, inLink));
  };

  const copy = (node: Node, to: Node, depth: number, inLink: boolean): void => {
    if (node.nodeType === Node.TEXT_NODE) {
      to.appendChild(doc.createTextNode((node as Text).data));
      return;
    }
    if (node.nodeType !== Node.ELEMENT_NODE || depth > MAX_DEPTH) return;
    const el = node as Element;
    const tag = el.localName;
    // Only HTML elements: an <svg> or <math> subtree is dropped whole below.
    if (el.namespaceURI !== "http://www.w3.org/1999/xhtml") return;

    if (BLOCK_TAGS.has(tag) || INLINE_TAGS.has(tag)) {
      const out = doc.createElement(tag);
      if (tag === "h2" || tag === "h3") {
        const id = ids.get(el);
        if (id) {
          out.id = id;
          headings.push({ id, level: tag === "h2" ? 2 : 3, text: (el.textContent ?? "").trim() });
        }
      }
      if (tag !== "br") copyChildren(el, out, depth + 1, inLink);
      to.appendChild(out);
      return;
    }

    if (tag === "a") {
      const href = (el.getAttribute("href") ?? "").trim();
      const external = inLink ? null : httpsUrl(href);
      const fragment = inLink ? null : fragmentTarget(href);
      if (!external && !fragment) {
        // Not a link we follow: its text stays.
        copyChildren(el, to, depth + 1, inLink);
        return;
      }
      const out = doc.createElement("button");
      out.type = "button";
      out.className = "link-btn ut99-help-link";
      if (external) {
        // Opened by the launcher's https-only opener (the [data-extlink] click
        // handler in main.ts), never by the webview.
        out.dataset.extlink = external;
        out.title = external;
      } else if (fragment) {
        out.dataset.ut99HelpTo = fragment;
      }
      copyChildren(el, out, depth + 1, true);
      to.appendChild(out);
      return;
    }

    if (INLINE_UNKNOWN.has(tag)) copyChildren(el, to, depth + 1, inLink);
    // Everything else, <img>, <script>, <style>, <iframe>, <object>, <div>,
    // forms included, is left out with what it holds.
  };

  copyChildren(source.body, content, 0, false);
  return { content, headings };
}
