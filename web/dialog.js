/**
 * In-page confirmation and text prompts.
 *
 * A plugin's web view runs in `<iframe sandbox="allow-scripts">`, which does
 * **not** include `allow-modals`. In that frame `window.confirm()` returns
 * `false` without showing anything and `window.prompt()` returns `null`, so a
 * delete that waited for "OK" never happened and a rename never applied — the
 * page looked like it ignored the click. These helpers draw the question in
 * the page itself, so the answer is the user's real choice.
 *
 * API (all return a Promise):
 *   confirm({ title, body, confirm, cancel, danger }) → boolean
 *   prompt({ title, body, value, placeholder, confirm, cancel }) → string|null
 *   code({ title, body, warning, code, note, confirm, onCopy }) → boolean
 *
 * With `allow-modals` absent there is no way to block: the caller awaits the
 * answer, which is exactly what the native dialog did synchronously.
 */

import { t } from "./i18n.js";

/** The dialog currently open, if any (one at a time, as a modal would be). */
let open = null;

function keyHandler(event) {
  if (!open) return;
  if (event.key === "Escape") {
    event.preventDefault();
    // Stop the event before the app's bubble-phase Escape handler can also
    // close the settings/history page behind this modal.
    event.stopPropagation();
    open.close(open.cancelValue);
  }
}

/**
 * Builds the modal shell shared by both helpers. `onConfirm(nextClose)` gets
 * the field's current value (undefined for a plain confirmation).
 */
function show({
  title,
  body,
  confirmLabel,
  cancelLabel,
  danger,
  field,
  warning,
  code,
  note,
  onCopy,
  copyLabel,
  onSave,
  saveLabel,
  wide,
  fileLabel,
  fileAccept,
}) {
  if (open) open.close(open.cancelValue);

  return new Promise((resolve) => {
    const overlay = document.createElement("div");
    overlay.className = "dialog-overlay";

    const box = document.createElement("div");
    box.className = `dialog${danger ? " danger" : ""}${wide ? " wide" : ""}`;
    box.setAttribute("role", "dialog");
    box.setAttribute("aria-modal", "true");

    const head = document.createElement("div");
    head.className = "dialog-title";
    head.textContent = title;
    box.appendChild(head);

    if (body) {
      const text = document.createElement("div");
      text.className = "dialog-body";
      text.textContent = body;
      box.appendChild(text);
    }

    if (warning) {
      const callout = document.createElement("div");
      callout.className = "dialog-warning";
      callout.textContent = warning;
      box.appendChild(callout);
    }

    // A read-only block of monospaced text (a command to run by hand). The
    // text stays selectable; the Copy (and optional Save) actions live in the
    // footer row beside Close, styled as the same dialog button.
    if (code) {
      const block = document.createElement("div");
      block.className = "dialog-code-block";
      const pre = document.createElement("pre");
      pre.className = "dialog-code";
      pre.textContent = code;
      block.appendChild(pre);
      box.appendChild(block);
    }
    if (note) {
      const hint = document.createElement("div");
      hint.className = "dialog-note";
      hint.textContent = note;
      box.appendChild(hint);
    }

    let input = null;
    if (field) {
      if (field.multiline) {
        input = document.createElement("textarea");
        input.className = "dialog-input dialog-textarea";
        input.rows = 10;
        input.spellcheck = false;
      } else {
        input = document.createElement("input");
        input.className = "dialog-input";
        input.type = "text";
      }
      input.value = field.value || "";
      if (field.placeholder) input.placeholder = field.placeholder;
      input.spellcheck = false;
      box.appendChild(input);

      // An optional file picker beside the text field: choosing a file fills
      // the field, so the user can still inspect or edit its contents before
      // confirming. Dropping a file onto a textarea does the same (a
      // sandboxed page has no download path, but drag-and-drop works).
      if (fileLabel && fileAccept) {
        const row = document.createElement("div");
        row.className = "dialog-file-row";
        const picker = document.createElement("input");
        picker.type = "file";
        picker.accept = fileAccept;
        picker.hidden = true;
        const choose = document.createElement("button");
        choose.type = "button";
        choose.className = "dialog-btn";
        choose.textContent = fileLabel;
        const loadFile = (file) => {
          if (!file) return;
          const reader = new FileReader();
          reader.onload = () => {
            input.value = String(reader.result || "");
            input.classList.remove("invalid");
            input.focus();
          };
          reader.onerror = () => input.classList.add("invalid");
          reader.readAsText(file);
        };
        choose.addEventListener("click", () => picker.click());
        picker.addEventListener("change", () => loadFile(picker.files?.[0]));
        if (field.multiline) {
          input.addEventListener("dragover", (event) => {
            event.preventDefault();
            input.classList.add("dragging");
          });
          input.addEventListener("dragleave", () => input.classList.remove("dragging"));
          input.addEventListener("drop", (event) => {
            event.preventDefault();
            input.classList.remove("dragging");
            loadFile(event.dataTransfer?.files?.[0]);
          });
        }
        row.append(choose, picker);
        box.appendChild(row);
      }
    }

    const actions = document.createElement("div");
    actions.className = "dialog-actions";
    let cancel = null;
    // A single-action dialog passes `cancel: null` and gets only its close
    // button; the confirmation and prompt helpers leave it unset.
    if (cancelLabel !== null) {
      cancel = document.createElement("button");
      cancel.type = "button";
      cancel.className = "dialog-btn";
      cancel.textContent = cancelLabel || t("dialog.cancel");
      actions.appendChild(cancel);
    }
    if (code && typeof onSave === "function") {
      const saveText = saveLabel || t("dialog.saveFile");
      const save = document.createElement("button");
      save.type = "button";
      save.className = "dialog-btn";
      save.textContent = saveText;
      save.addEventListener("click", async () => {
        const ok = await onSave(code);
        if (!ok) return;
        save.textContent = t("msg.saved");
        save.disabled = true;
        setTimeout(() => {
          if (!save.isConnected) return;
          save.textContent = saveText;
          save.disabled = false;
        }, 1200);
      });
      actions.appendChild(save);
    }
    if (code && typeof onCopy === "function") {
      const copyText = copyLabel || t("agent.copyCommand");
      const copy = document.createElement("button");
      copy.type = "button";
      copy.className = "dialog-btn";
      copy.textContent = copyText;
      copy.addEventListener("click", async () => {
        const ok = await onCopy(code);
        if (!ok) return;
        copy.textContent = t("msg.copied");
        copy.disabled = true;
        setTimeout(() => {
          if (!copy.isConnected) return;
          copy.textContent = copyText;
          copy.disabled = false;
        }, 1200);
      });
      actions.appendChild(copy);
    }
    const accept = document.createElement("button");
    accept.type = "button";
    accept.className = `dialog-btn${danger ? " danger" : " primary"}`;
    accept.textContent = confirmLabel || t("dialog.ok");
    actions.appendChild(accept);
    box.appendChild(actions);

    const finish = (value) => {
      if (!open || open.overlay !== overlay) return;
      open = null;
      document.removeEventListener("keydown", keyHandler, true);
      overlay.remove();
      resolve(value);
    };
    const close = (value) => finish(value);
    const confirmValue = field ? undefined : true;
    const cancelValue = field ? null : false;

    open = { overlay, close, cancelValue };
    document.addEventListener("keydown", keyHandler, true);

    cancel?.addEventListener("click", () => close(cancelValue));
    accept.addEventListener("click", () => {
      if (!field) return close(true);
      // An empty answer is refused, as an empty name has nothing to set.
      const value = input.value.trim();
      if (!value) {
        input.focus();
        input.classList.add("invalid");
        return;
      }
      close(value);
    });
    overlay.addEventListener("mousedown", (event) => {
      // A click on the backdrop is a cancel; one inside the box is not.
      if (event.target === overlay) close(cancelValue);
    });
    if (input) {
      if (!field.multiline) {
        input.addEventListener("keydown", (event) => {
          if (event.key === "Enter") {
            event.preventDefault();
            accept.click();
          }
        });
      }
      input.addEventListener("input", () => input.classList.remove("invalid"));
    }

    overlay.appendChild(box);
    document.body.appendChild(overlay);
    (input || accept).focus();
    if (input && !field.multiline) input.select();
  });
}

/** A yes/no question. Resolves `true` only when the user confirms. */
export function confirmDialog(options) {
  return show({
    title: options.title || t("dialog.confirmTitle"),
    body: options.body || "",
    confirmLabel: options.confirm,
    cancelLabel: options.cancel,
    danger: options.danger,
  });
}

/** A one-line text question. Resolves the trimmed text, or `null` on cancel. */
export function promptDialog(options) {
  return show({
    title: options.title || t("dialog.promptTitle"),
    body: options.body || "",
    confirmLabel: options.confirm,
    cancelLabel: options.cancel,
    danger: false,
    field: { value: options.value || "", placeholder: options.placeholder },
  });
}
/** An informational dialog around a command to run by hand. One Close action,
 * and an optional Copy button when the caller offers a clipboard writer. */
export function codeDialog(options) {
  return show({
    title: options.title || "",
    body: options.body || "",
    confirmLabel: options.confirm || t("dialog.close"),
    cancelLabel: null,
    warning: options.warning || "",
    code: options.code || "",
    note: options.note || "",
    onCopy: options.onCopy,
    copyLabel: options.copyLabel,
    onSave: options.onSave,
    saveLabel: options.saveLabel,
    wide: options.wide,
  });
}

/** A multi-line text dialog: resolves the trimmed text, or `null` on cancel.
 * With `fileLabel`/`fileAccept` it also offers a file picker (and drag-drop)
 * that fills the textarea, which is how configuration import reads its JSON. */
export function textDialog(options) {
  return show({
    title: options.title || "",
    body: options.body || "",
    confirmLabel: options.confirm,
    cancelLabel: options.cancel,
    warning: options.warning || "",
    note: options.note || "",
    wide: true,
    field: {
      value: options.value || "",
      placeholder: options.placeholder,
      multiline: true,
    },
    fileLabel: options.fileLabel,
    fileAccept: options.fileAccept,
  });
}
