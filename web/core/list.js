/**
 * Keyed list reconciliation, the panel's one answer to "this list changed
 * slightly, redraw it".
 *
 * Every list in the panel (history rows, agent cards, provider cards, model
 * rows, tools) used to be rebuilt with `innerHTML = ""` and a fresh set of
 * listeners. That is why a background turn scrolling the history list jumped it
 * to the top three times a second, why open dropdowns were left floating on
 * `body`, and why typing in a model row lost the caret on every chip click.
 *
 * `patchList` keeps a keyed node per item and only touches what changed:
 *
 *   - an item whose key is new is created once;
 *   - an item whose key is still there is `update`d in place, so focus, caret,
 *     text selection and open popovers survive;
 *   - keyed nodes are re-ordered by moving the minimum number of them;
 *   - nodes whose key disappeared are removed.
 *
 * `create(item)` builds the node and attaches its listeners once; `update` is
 * called for a new item and for an existing one whose `signature` changed, so a
 * cheap signature (a small string or array) keeps a list of 40 rows from
 * re-running its body on every poll.
 */

/** @type {WeakMap<Node, Map<string, {node: Node, signature: string}>>} */
const stores = new WeakMap();

/**
 * @param {Node} container
 * @param {Array<object>} items  in painting order
 * @param {object} options
 * @param {(item: object) => string} options.key       stable identity
 * @param {(item: object) => Node} options.create      builds a node for a new key
 * @param {(node: Node, item: object) => void} [options.update]     repaint in place
 * @param {(item: object) => string} [options.signature]            change token
 * @param {(node: Node) => void} [options.remove]      cleanup before a node is dropped
 * @returns {Map<string, Node>} the live keyed nodes, by key
 */
export function patchList(container, items, options) {
  const { key, create, update, signature, remove } = options;
  let previous = stores.get(container);
  if (!previous) {
    previous = new Map();
    stores.set(container, previous);
  }

  const current = new Map();
  const ordered = [];
  for (const item of items) {
    const id = key(item);
    const sig = signature ? String(signature(item)) : "";
    const existing = previous.get(id);
    if (existing) {
      if (update && sig !== existing.signature) update(existing.node, item);
      current.set(id, { node: existing.node, signature: sig });
      ordered.push(existing.node);
    } else {
      // A brand-new node is painted once, whatever its signature, so `update`
      // only has to handle an item's contents (create may leave it blank).
      const node = create(item);
      if (update) update(node, item);
      current.set(id, { node, signature: sig });
      ordered.push(node);
    }
  }

  for (const [id, entry] of previous) {
    if (current.has(id)) continue;
    if (remove) remove(entry.node);
    entry.node.remove();
  }
  stores.set(container, current);

  // Move only what is out of place: walk the desired order and insert a node
  // before the cursor only when it is not already the next child.
  let cursor = container.firstChild;
  for (const node of ordered) {
    if (cursor === node) {
      cursor = cursor.nextSibling;
      continue;
    }
    container.insertBefore(node, cursor);
  }
}

/** Forgets a container's keyed state (call when its contents change meaning,
 * e.g. a fresh transcript replacing a chat). The nodes themselves stay. */
export function resetList(container) {
  stores.delete(container);
}