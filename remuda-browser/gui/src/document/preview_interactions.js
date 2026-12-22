function installPreviewInteractions(openLink, showImages) {
    if (window !== window.top) return;
    const closest = Function.call.bind(Element.prototype.closest);
    const anchorHref = Function.call.bind(Object.getOwnPropertyDescriptor(HTMLAnchorElement.prototype, 'href').get);

    if (showImages) {
        const addStyles = () => {
            // Supply a print default at lower priority than the document's CSS.
            const print = document.createElement('style');
            print.textContent = `@layer { @media print { :where(body) {
                font-size: 10.5pt; line-height: 1.4;
            } } }`;
            document.head.prepend(print);

            const style = document.createElement('style');
            style.textContent = `
                a[href] { cursor: pointer }
                img { cursor: zoom-in }
                dialog[data-remuda-image] { box-sizing: border-box; inset: 0; width: 100%; height: 100%;
                    max-width: none; max-height: none; margin: 0; padding: 0; border: 0;
                    color: CanvasText; background: Canvas; overflow: hidden; }
                dialog[data-remuda-image] > header { display: flex; padding: 6px; gap: 6px;
                    justify-content: end; flex: none; }
                dialog[data-remuda-image] button { cursor: pointer; display: grid; place-items: center;
                    min-width: 36px; min-height: 36px; padding: 6px; color: inherit; }
                dialog[data-remuda-image] button svg { width: 18px; height: 18px; }
                dialog[data-remuda-image] > section { flex: 1; min-height: 0; overflow: auto; }
                dialog[data-remuda-image] img { display: block; max-width: none; height: auto;
                    margin: 0 auto; user-select: none; }
            `;
            document.head.append(style);
        };
        if (document.head) addStyles();
        else document.addEventListener('DOMContentLoaded', addStyles, {once: true});

        // Handle an image before an enclosing link or the document's own click handler.
        document.addEventListener('click', event => {
            if (!event.isTrusted || !(event.target instanceof HTMLImageElement)) return;
            const image = event.target;
            if (!image.naturalWidth || closest(image, 'dialog[data-remuda-image]')) return;
            event.preventDefault();
            event.stopImmediatePropagation();
            expandImage(image);
        }, true);
    }

    if (openLink) {
        window.addEventListener('click', event => {
            if (!event.isTrusted || event.defaultPrevented || !(event.target instanceof Element)) return;
            const anchor = closest(event.target, 'a[href]');
            if (!(anchor instanceof HTMLAnchorElement)) return;
            const href = anchorHref(anchor);
            const next = new URL(href);
            if (next.protocol === location.protocol && next.host === location.host
                && next.pathname === location.pathname && next.search === location.search) return;
            event.preventDefault();
            openLink(href);
        });
    }
}

function expandImage(original) {
    const dialog = document.createElement('dialog');
    dialog.dataset.remudaImage = '';
    dialog.setAttribute('aria-label', original.alt || 'Image preview');
    dialog.style.flexDirection = 'column';
    const toolbar = document.createElement('header');
    const viewport = document.createElement('section');
    const image = document.createElement('img');
    image.src = original.currentSrc || original.src;
    image.alt = original.alt;
    image.draggable = false;
    viewport.append(image);
    dialog.append(toolbar, viewport);
    document.body.append(dialog);
    dialog.showModal();
    dialog.style.display = 'flex';
    const pan = remudaImagePan(image, viewport, true);
    for (const [icon, label, action] of [
        ['M21 21l-4.35-4.35 M8 11h6 M19 11a8 8 0 1 1-16 0 8 8 0 0 1 16 0Z',
            'Zoom out', () => pan.scaleBy(0.8)],
        ['M21 21l-4.35-4.35 M8 11h6 M11 8v6 M19 11a8 8 0 1 1-16 0 8 8 0 0 1 16 0Z',
            'Zoom in', () => pan.scaleBy(1.25)],
        ['M8 3H3v5 M16 3h5v5 M8 21H3v-5 M16 21h5v-5 M8 8h8v8H8Z',
            'Fit image', () => pan.setZoom(1)],
        ['M6 6l12 12 M18 6 6 18', 'Close image', () => dialog.close()],
    ]) {
        const button = document.createElement('button');
        button.type = 'button';
        const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
        svg.setAttribute('viewBox', '0 0 24 24');
        svg.setAttribute('aria-hidden', 'true');
        svg.setAttribute('fill', 'none');
        svg.setAttribute('stroke', 'currentColor');
        svg.setAttribute('stroke-width', '2');
        svg.setAttribute('stroke-linecap', 'round');
        svg.setAttribute('stroke-linejoin', 'round');
        const path = document.createElementNS(svg.namespaceURI, 'path');
        path.setAttribute('d', icon);
        svg.append(path);
        button.append(svg);
        button.setAttribute('aria-label', label);
        button.title = label;
        button.addEventListener('click', action);
        toolbar.append(button);
    }
    toolbar.lastElementChild.focus();
    dialog.addEventListener('close', () => {
        pan.close();
        dialog.remove();
        original.closest('a[href], button, [tabindex]')?.focus();
    }, {once: true});
}
