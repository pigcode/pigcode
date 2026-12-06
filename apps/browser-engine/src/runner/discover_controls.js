// Called in an isolated world. The arguments are DOM nodes with a click
// listener in the page's world. Never mark or modify the inspected document.
function (...clickTargets) {
    const registered = new Set(clickTargets);
    const controls = [];
    const labeled = new Set();
    const roots = [document];
    let visited = 0;
    let limited = false;
    const visible = el => el.checkVisibility({ opacityProperty: true, visibilityProperty: true });
    const composedParent = el => el.parentElement || el.getRootNode().host;
    function excluded(el) {
        for (let parent = el; parent; parent = composedParent(parent)) {
            if (parent.inert || parent.getAttribute('aria-hidden') === 'true') return true;
        }
        return false;
    }
    function nameOf(el) {
        const root = el.getRootNode();
        const ids = (el.getAttribute('aria-labelledby') || '').trim().split(/\s+/).filter(Boolean);
        const named = ids.map(id => root.getElementById(id)?.textContent || '').join(' ').trim();
        return (named || el.getAttribute('aria-label') || el.innerText || el.title || '')
            .replace(/\s+/g, ' ').trim().slice(0, 120);
    }
    function disabled(el) {
        for (let parent = el; parent; parent = composedParent(parent)) {
            if (parent.inert || parent.getAttribute('aria-disabled') === 'true') return true;
        }
        return el.matches(':disabled');
    }
    while (roots.length && !limited) {
        const walk = document.createTreeWalker(roots.pop(), NodeFilter.SHOW_ELEMENT);
        for (let el = walk.nextNode(); el; el = walk.nextNode()) {
            if (++visited > 20000 || controls.length >= 256) {
                limited = true;
                break;
            }
            if (el.shadowRoot) roots.push(el.shadowRoot);
            let checkbox = null;
            if (el instanceof HTMLLabelElement) {
                const input = el.control;
                if (!(input instanceof HTMLInputElement) || input.type !== 'checkbox' || labeled.has(input)) continue;
                const rect = input.getBoundingClientRect();
                if (visible(input) && rect.width > 2 && rect.height > 2) continue;
                checkbox = input;
            } else if (el instanceof HTMLDivElement) {
                // The AX tree already describes native roles and editable fields.
                if (el.isContentEditable || el.closest('button,a[href],label,select,textarea,[contenteditable=true]')) continue;
                if (!registered.has(el) && !el.hasAttribute('onclick')) {
                    const parent = composedParent(el);
                    if (getComputedStyle(el).cursor !== 'pointer' ||
                        (parent && getComputedStyle(parent).cursor === 'pointer')) continue;
                }
            } else {
                continue;
            }
            if (!visible(el) || excluded(el) || getComputedStyle(el).pointerEvents === 'none') continue;
            const rect = el.getBoundingClientRect();
            if (rect.width < 2 || rect.height < 2) continue;
            const name = nameOf(el);
            if (!name) continue;
            if (checkbox) labeled.add(checkbox);
            controls.push([el, checkbox, name, disabled(el) || (checkbox ? disabled(checkbox) : false),
                checkbox ? checkbox.checked : null]);
        }
    }
    return [limited, ...controls];
}
