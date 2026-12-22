function setPreviewPageZoom(factor) {
    const root = document.documentElement;
    const style = root.style;
    const key = '__remudaPreviewOriginalZoom';
    if (factor === 1) {
        const original = root[key];
        if (original) {
            style.setProperty('zoom', original.value, original.priority);
            delete root[key];
        }
        return;
    }

    const original = root[key] ??= {
        value: style.getPropertyValue('zoom'),
        priority: style.getPropertyPriority('zoom'),
        scale: Number.parseFloat(getComputedStyle(root).zoom) || 1,
    };
    style.setProperty('zoom', String(original.scale * factor), 'important');
}
