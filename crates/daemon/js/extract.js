// [Claude] Turns the page into Markdown, inside an isolated world of the tab, after Readability, Turndown and its plugin
// [Claude] for GitHub-flavored Markdown, which page.rs puts before this script in the same function.
// [Claude] The isolated world shares the DOM of the page but not its JavaScript, so the scripts of the page can neither
// [Claude] see these scripts nor change the functions they use.
// [Claude] With `firstNumber`, every clickable thing that shows gets a number, counting from `firstNumber`, written
// [Claude] after it in the Markdown as ⟦12⟧, and the elements are kept in `globalThis.webFetchElements` of the isolated
// [Claude] world, where the click of page.rs finds them; the dialogs that the main content leaves out then get a section
// [Claude] of their own at the end.
// [Claude] Without `firstNumber` (null), the page is extracted as before clicks existed: nothing is numbered, frames
// [Claude] and forms are left out, and there is no section for dialogs.
// [Claude] Returns a JSON text: {title, address, markdown, wholePage, count}, where count is how many numbers were given.
function webFetchExtract(raw, minMainContentChars, firstNumber) {
  const invisible = new Set(["script", "style", "noscript", "template", "svg", "canvas", "link", "meta", "object", "embed"]);
  const clickable =
    "a[href], button, input[type=button], input[type=submit], input[type=reset], input[type=image], summary, " +
    "input[type=checkbox], input[type=radio], label, " +
    "[role=button], [role=link], [role=tab], [role=menuitem], [role=menuitemcheckbox], [role=menuitemradio], " +
    "[role=checkbox], [role=radio], [role=switch], [role=option]";
  const dialogs = "dialog, [role=dialog], [role=alertdialog], [aria-modal=true]";
  const numbers = new Map();
  const elements = [];
  const numbered = firstNumber !== null;

  // [Claude] Returns the document of a frame when the frame is of the same origin as the page, else null.
  function frameDocument(frame) {
    try {
      const doc = frame.contentDocument;
      return doc && doc.body ? doc : null;
    } catch (e) {
      return null;
    }
  }

  // [Claude] Returns whether an element doesn't show.
  // PEARL: [Claude] checkVisibility() returns false for an element with `display: contents`, because such an element
  // [Claude] has no box of its own, although its children show as if they were in its parent.
  // [Claude] The product cards of Coolblue and Gamma are such elements, so such an element is kept, and its children
  // [Claude] are judged one by one.
  function isHidden(element) {
    if (!element.checkVisibility || element.checkVisibility()) return false;
    return element.ownerDocument.defaultView.getComputedStyle(element).display !== "contents";
  }

  // [Claude] Returns whether an element shows with a box that can be clicked.
  function shows(element) {
    if (element.checkVisibility && !element.checkVisibility({ visibilityProperty: true })) return false;
    const box = element.getBoundingClientRect();
    return box.width > 0 && box.height > 0;
  }

  // [Claude] Returns whether an element is a dialog, such as the cookie notice that covers bol.com, which Readability
  // [Claude] would otherwise take for the main content, because it is the longest text that is all in one place.
  // [Claude] When numbering, a layer fixed over at least a quarter of the window counts as a dialog too, because cookie
  // [Claude] walls such as the one of Buienradar are such layers without saying that they are dialogs, and Readability
  // [Claude] would otherwise take the text of the wall for the main content and leave out its buttons.
  function isDialog(element) {
    if (element.matches(dialogs)) return true;
    if (!numbered || element === document.body || element === document.documentElement) return false;
    const view = element.ownerDocument.defaultView;
    if (view.getComputedStyle(element).position !== "fixed") return false;
    const box = element.getBoundingClientRect();
    const width = Math.min(box.right, view.innerWidth) - Math.max(box.left, 0);
    const height = Math.min(box.bottom, view.innerHeight) - Math.max(box.top, 0);
    return width > 0 && height > 0 && width * height >= 0.25 * view.innerWidth * view.innerHeight;
  }

  // [Claude] Returns whether an element is inside a dialog.
  function inDialog(element) {
    for (let outer = element.parentElement; outer; outer = outer.parentElement) {
      if (isDialog(outer)) return true;
    }
    return false;
  }

  function isLink(element) {
    const role = element.getAttribute("role");
    return role ? role === "link" : element.localName === "a";
  }

  // [Claude] Returns the elements under `root` for which `test` is true, also inside open shadow roots.
  function deepAll(root, test) {
    const found = [];
    for (const element of root.querySelectorAll("*")) {
      if (test(element)) found.push(element);
      if (element.shadowRoot) found.push(...deepAll(element.shadowRoot, test));
    }
    return found;
  }

  // [Claude] Numbers the clickable things under `root` that show and are enabled, in the order of the document, and
  // [Claude] those in open shadow roots and in the frames of the same origin.
  // [Claude] A clickable thing inside one already numbered is left out, because a click on the middle of the outer
  // [Claude] one mostly lands on the inner one anyway.
  function number(root) {
    for (const element of [root, ...root.querySelectorAll("*")]) {
      if (element.localName === "iframe") {
        const doc = shows(element) ? frameDocument(element) : null;
        if (doc) number(doc.body);
        continue;
      }
      if (element.shadowRoot) {
        for (const child of element.shadowRoot.children) number(child);
      }
      if (!element.matches(clickable) || element.closest("svg, template, noscript")) continue;
      if (element.localName === "label" && !choice(element.control)) continue;
      if (element.disabled || element.getAttribute("aria-disabled") === "true" || !shows(element)) continue;
      const outer = element.parentElement && element.parentElement.closest(clickable);
      if (outer && numbers.has(outer)) continue;
      numbers.set(element, firstNumber + elements.length);
      elements.push(element);
    }
  }

  // [Claude] Returns what a clickable thing says, on one line.
  function labelOf(element) {
    let label = (element.innerText || "").trim();
    if (!label) label = element.getAttribute("aria-label") || element.getAttribute("title") || "";
    if (!label && choice(element)) label = [...element.labels].map((l) => l.innerText).join(" ");
    if (!label && element.localName === "input" && !choice(element)) label = element.value || element.getAttribute("alt") || "";
    if (!label) {
      const image = element.querySelector("img[alt]");
      label = image ? image.getAttribute("alt") : "";
    }
    label = label.replace(/\s+/g, " ").trim();
    return label.length > 120 ? label.slice(0, 119) + "…" : label;
  }

  // [Claude] Returns whether an element is a checkbox or a radio button.
  // [Claude] Its label counts as a clickable thing too, because pages such as the cookie wall of Buienradar hide the
  // [Claude] radio buttons themselves and show only their labels.
  function choice(element) {
    return !!element && element.localName === "input" && (element.type === "checkbox" || element.type === "radio");
  }

  // [Claude] Returns what kind of clickable thing an element is, with its state when it has one.
  function kindOf(element) {
    const input = element.localName === "label" ? element.control : element;
    if (choice(input)) return input.type + (input.checked ? ", on" : ", off");
    const role = element.getAttribute("role");
    const kind = role && role !== "button" ? role : "button";
    const state =
      element.getAttribute("aria-checked") || element.getAttribute("aria-selected") || element.getAttribute("aria-pressed");
    return kind + (state === "true" ? ", on" : state === "false" ? ", off" : "");
  }

  // [Claude] Returns an element that Turndown writes as `text` exactly, without escaping its brackets.
  // [Claude] Its own text is trimmed, because Turndown would otherwise write a space at its edge once more.
  function control(doc, text) {
    const element = doc.createElement("web-fetch-control");
    element.setAttribute("data-text", text);
    element.textContent = text.trim();
    return element;
  }

  // [Claude] Writes the number of a clickable thing into its copy: after a link, which keeps its text and address;
  // [Claude] in place of anything else, as `[button: Akkoord ⟦12⟧]`.
  // [Claude] A link is marked after the walk of visibleCopy, when what doesn't show has left its copy, so that a link
  // [Claude] that is left with no text gets its label.
  function mark(live, copy, n) {
    const doc = copy.ownerDocument;
    if (isLink(live)) {
      if (!copy.textContent.trim()) {
        const label = labelOf(live);
        if (label) copy.textContent = label;
      }
      copy.after(control(doc, " ⟦" + n + "⟧"));
    } else {
      copy.replaceWith(control(doc, "[" + kindOf(live) + ": " + (labelOf(live) || "no label") + " ⟦" + n + "⟧]"));
    }
  }

  // [Claude] Returns a copy of a node of the page as visibleCopy makes it, or null for a node that doesn't show.
  function copyNode(node, withoutDialogs) {
    if (node.nodeType === Node.ELEMENT_NODE) return visibleCopy(node, withoutDialogs);
    if (node.nodeType === Node.TEXT_NODE) return node.cloneNode();
    return null;
  }

  // [Claude] Copies `live` without what doesn't show (scripts, styles, hidden elements), with absolute addresses in
  // [Claude] links and images, with the numbers of clickable things, and, when numbering, with what shows of open
  // [Claude] shadow roots in place of the light content of their hosts, and with the content of the frames of the same
  // [Claude] origin in place of the frames.
  // [Claude] Returns null when `live` itself doesn't show.
  // [Claude] Hidden elements are found on the live page, because only the live page has computed styles, and the copy
  // [Claude] is walked in step with it, because a copy made in one go has the same elements in the same order.
  // [Claude] A shadow root shows the light content of its host only where its slots are, so a slot is copied as what is
  // [Claude] assigned to it.
  function visibleCopy(live, withoutDialogs) {
    const copy = live.cloneNode(true);
    const lives = [live, ...live.querySelectorAll("*")];
    const copies = [copy, ...copy.querySelectorAll("*")];
    const dropped = [];
    const marks = [];
    for (let i = 0; i < lives.length && i < copies.length; i++) {
      const element = lives[i];
      const name = element.localName;
      if (name === "iframe") {
        const doc = numbered && !isHidden(element) ? frameDocument(element) : null;
        if (doc) {
          const inner = visibleCopy(doc.body, withoutDialogs);
          const frame = copy.ownerDocument.createElement("div");
          while (inner.firstChild) frame.appendChild(inner.firstChild);
          copies[i].replaceWith(frame);
        } else {
          dropped.push(copies[i]);
        }
      } else if (invisible.has(name) || isHidden(element) || (withoutDialogs && isDialog(element))) {
        dropped.push(copies[i]);
      } else {
        if (name === "a" && element.href) {
          copies[i].setAttribute("href", element.href);
        } else if (name === "img" && (element.currentSrc || element.src)) {
          copies[i].setAttribute("src", element.currentSrc || element.src);
        }
        if (numbered) {
          const shown =
            name === "slot" ? element.assignedNodes({ flatten: true }) : element.shadowRoot ? element.shadowRoot.childNodes : null;
          if (shown && (name !== "slot" || shown.length)) {
            copies[i].replaceChildren(...[...shown].map((node) => copyNode(node, withoutDialogs)).filter((node) => node));
          }
        }
        const n = numbers.get(element);
        if (n !== undefined) marks.push([element, copies[i], n]);
      }
    }
    if (dropped[0] === copy) return null;
    for (const element of dropped) element.remove();
    for (const [element, elementCopy, n] of marks) mark(element, elementCopy, n);
    return copy;
  }

  const turndown = new TurndownService({ headingStyle: "atx", codeBlockStyle: "fenced", bulletListMarker: "-" });
  turndown.use(turndownPluginGfm.gfm);
  // [Claude] Leave forms in when numbering, because cookie notices put their buttons in forms.
  const removed = ["script", "style", "noscript", "template", "iframe", "svg", "canvas", "button", "select"];
  turndown.remove(numbered ? removed : removed.concat(["form"]));
  turndown.addRule("controls", {
    filter: function (node) {
      return node.nodeName === "WEB-FETCH-CONTROL";
    },
    replacement: function (content, node) {
      return node.getAttribute("data-text") || content;
    },
  });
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

  const body = document.body || document.documentElement;
  if (numbered) number(body);
  let markdown = "";
  let wholePage = true;
  if (!raw) {
    try {
      // [Claude] Give Readability only what shows, without dialogs, rather than the whole document.
      const doc = document.cloneNode(false);
      doc.appendChild(doc.importNode(document.documentElement, false));
      doc.documentElement.appendChild(doc.importNode(visibleCopy(body, true) || document.createElement("body"), true));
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
    const copy = visibleCopy(body, !raw);
    markdown = copy ? turndown.turndown(copy) : "";
  }
  if (numbered && !raw) {
    // [Claude] Add the dialogs that show, outermost only, because the main content leaves them out, and a cookie
    // [Claude] notice that covers the page is something to click.
    const shown = deepAll(document, (d) => isDialog(d) && shows(d)).filter((d) => !inDialog(d));
    const copies = shown.map((d) => visibleCopy(d, false)).filter((copy) => copy);
    const texts = copies.map((copy) => turndown.turndown(copy).trim()).filter((text) => text);
    if (texts.length) markdown += "\n\n## Dialog on the page\n\n" + texts.join("\n\n");
  }
  // [Claude] Make one space of the spaces before a number, where Turndown has already written one after a link.
  markdown = markdown.replace(/[ \t]+⟦/g, " ⟦").replace(/\n{3,}/g, "\n\n").trim();
  if (numbered) globalThis.webFetchElements = { first: firstNumber, list: elements };
  return JSON.stringify({
    title: document.title || "",
    address: location.href,
    markdown: markdown,
    wholePage: wholePage,
    count: elements.length,
  });
}
