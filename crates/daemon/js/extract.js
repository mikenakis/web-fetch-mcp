// [Claude] Turns the page into Markdown, inside an isolated world of the tab, after Readability, Turndown and its plugin
// [Claude] for GitHub-flavored Markdown, which page.rs puts before this script in the same function.
// [Claude] The isolated world shares the DOM of the page but not its JavaScript, so the scripts of the page can neither
// [Claude] see these scripts nor change the functions they use.
// [Claude] Returns a JSON text: {title, address, markdown, wholePage}.
function webFetchExtract(raw, minMainContentChars) {
  // [Claude] Copy the body without what doesn't show (scripts, styles, hidden elements) and with absolute addresses
  // [Claude] in links and images.
  // [Claude] Hidden elements are found on the live page, because only the live page has computed styles, and the copy
  // [Claude] is walked in step with it, because a copy made in one go has the same elements in the same order.
  function visibleBody(withoutDialogs) {
    const live = document.body || document.documentElement;
    const copy = live.cloneNode(true);
    const lives = [live, ...live.querySelectorAll("*")];
    const copies = [copy, ...copy.querySelectorAll("*")];
    const invisible = new Set(["script", "style", "noscript", "template", "iframe", "svg", "canvas", "link", "meta", "object", "embed"]);
    const dropped = [];
    for (let i = 0; i < lives.length && i < copies.length; i++) {
      const element = lives[i];
      const name = element.localName;
      if (invisible.has(name) || isHidden(element) || (withoutDialogs && isDialog(element))) {
        dropped.push(copies[i]);
      } else if (name === "a" && element.href) {
        copies[i].setAttribute("href", element.href);
      } else if (name === "img" && (element.currentSrc || element.src)) {
        copies[i].setAttribute("src", element.currentSrc || element.src);
      }
    }
    for (const element of dropped) {
      if (element !== copy) element.remove();
    }
    return copy;
  }

  // [Claude] Returns whether an element doesn't show.
  // PEARL: [Claude] checkVisibility() returns false for an element with `display: contents`, because such an element
  // [Claude] has no box of its own, although its children show as if they were in its parent.
  // [Claude] The product cards of Coolblue and Gamma are such elements, so such an element is kept, and its children
  // [Claude] are judged one by one.
  function isHidden(element) {
    if (!element.checkVisibility || element.checkVisibility()) return false;
    return getComputedStyle(element).display !== "contents";
  }

  // [Claude] Returns whether an element is a dialog, such as the cookie notice that covers bol.com, which Readability
  // [Claude] would otherwise take for the main content, because it is the longest text that is all in one place.
  function isDialog(element) {
    const role = element.getAttribute("role");
    return element.localName === "dialog" || role === "dialog" || role === "alertdialog" || element.getAttribute("aria-modal") === "true";
  }

  const turndown = new TurndownService({ headingStyle: "atx", codeBlockStyle: "fenced", bulletListMarker: "-" });
  turndown.use(turndownPluginGfm.gfm);
  turndown.remove(["script", "style", "noscript", "template", "iframe", "svg", "canvas", "button", "select", "form"]);
  // [Claude] Keep only images that say what they show, and never inline images (data: addresses), which would fill a
  // [Claude] piece with base64.
  turndown.addRule("images", {
    filter: "img",
    replacement: function (content, node) {
      const alt = (node.getAttribute("alt") || "").trim().replace(/\s+/g, " ");
      const src = node.getAttribute("src") || "";
      if (!alt || !src || src.startsWith("data:")) return "";
      return "![" + alt.replace(/[\[\]]/g, "") + "](" + src + ")";
    },
  });

  let markdown = "";
  let wholePage = true;
  if (!raw) {
    try {
      // [Claude] Give Readability only what shows, without dialogs, rather than the whole document.
      const doc = document.cloneNode(false);
      doc.appendChild(doc.importNode(document.documentElement, false));
      doc.documentElement.appendChild(doc.importNode(visibleBody(true), true));
      const article = new Readability(doc).parse();
      if (article && article.content && (article.textContent || "").trim().length >= minMainContentChars) {
        markdown = turndown.turndown(article.content);
        wholePage = false;
      }
    } catch (e) {
      // [Claude] Fall back to the whole page, as when Readability finds nothing.
    }
  }
  if (wholePage) {
    markdown = turndown.turndown(visibleBody(!raw));
  }
  markdown = markdown.replace(/\n{3,}/g, "\n\n").trim();
  return JSON.stringify({ title: document.title || "", address: location.href, markdown: markdown, wholePage: wholePage });
}
