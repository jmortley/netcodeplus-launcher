// The UT2004 tab's question box, in the launcher's own style. A <dialog>
// keeps the keyboard inside it and closes on Escape by itself.

export interface Question {
  title: string;
  // Paragraphs, as plain text.
  text: string[];
  ok: string;
}

// Whether the player said yes. Escape, Cancel and a click outside mean no.
export function ask(q: Question): Promise<boolean> {
  const box = document.createElement("dialog");
  box.className = "ut2004-ask";
  const add = (parent: HTMLElement, tag: string, className: string, text = ""): HTMLElement => {
    const el = document.createElement(tag);
    el.className = className;
    el.textContent = text;
    parent.append(el);
    return el;
  };
  const body = add(box, "div", "ut2004-ask-body");
  const title = add(body, "h3", "", q.title);
  title.id = "ut2004-ask-title";
  box.setAttribute("aria-labelledby", title.id);
  for (const text of q.text) add(body, "p", "", text);
  const row = add(body, "div", "ut2004-ask-buttons");
  const cancel = add(row, "button", "ut99-secondary", "Cancel") as HTMLButtonElement;
  const ok = add(row, "button", "ut99-primary", q.ok) as HTMLButtonElement;
  cancel.type = ok.type = "button";
  return new Promise((resolve) => {
    cancel.addEventListener("click", () => box.close());
    ok.addEventListener("click", () => box.close("yes"));
    // The body fills the box, so only the space around it is the box itself.
    box.addEventListener("mousedown", (e) => {
      if (e.target === box) box.close();
    });
    box.addEventListener("close", () => {
      box.remove();
      resolve(box.returnValue === "yes");
    });
    document.body.append(box);
    box.showModal();
    ok.focus();
  });
}
