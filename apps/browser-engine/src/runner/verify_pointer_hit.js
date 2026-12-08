function (hit, checkbox, supplemental) {
    if (!this.isConnected || !hit.isConnected) return false;
    const parent = el => el.assignedSlot || el.parentNode || (el instanceof ShadowRoot ? el.host : null);
    if (supplemental) {
        if (!this.checkVisibility({opacityProperty: true, visibilityProperty: true})) return false;
        for (let el of [this, checkbox]) {
            for (; el; el = parent(el)) {
                if (el instanceof Element && (el.matches(':disabled,[inert],[aria-disabled="true"]') ||
                    (el !== checkbox && el.getAttribute('aria-hidden') === 'true'))) return false;
            }
        }
        if (checkbox && (!checkbox.isConnected || checkbox.type !== 'checkbox' || this.control !== checkbox)) return false;
    }
    for (let el = hit; el; el = parent(el)) {
        if (el === this) return true;
        // A nested link or button has its own activation behavior, even inside a label.
        if (supplemental && el !== checkbox && el instanceof Element &&
            el.matches('a[href],button,input,select,textarea,label,summary,[onclick],[role=button],[role=link],[role=checkbox],[role=radio],[role=switch],[contenteditable]:not([contenteditable=false])')) return false;
    }
    return false;
}
