(() => {
    const renderer = globalThis.mermaid;
    if (!renderer) return;

    const nonce = document.currentScript.nonce;
    const inline = document.querySelector('pre[data-remuda-diagram] > code.language-mermaid');
    const limits = { maxTextSize: 32768, maxEdges: 400 };
    renderer.initialize({
        ...limits,
        securityLevel: 'strict',
        startOnLoad: false,
        suppressErrorRendering: true,
        htmlLabels: false,
        theme: inline?.parentElement.dataset.remudaDiagram ??
            (matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'default'),
        secure: [
            'secure', 'securityLevel', 'startOnLoad', 'maxTextSize', 'maxEdges',
            'suppressErrorRendering', 'htmlLabels',
        ],
    });

    async function rasterize(block) {
        const root = document.createElement('div');
        root.style.width = '960px';
        document.body.append(root);
        const { svg } = await renderer.render(`inline-${nonce}`, block.textContent, root);
        root.innerHTML = svg;
        const element = root.querySelector('svg');
        const { width, height } = element.viewBox.baseVal;
        if (!(width > 0 && height > 0 && Number.isFinite(width + height))) {
            throw new Error('Invalid diagram size');
        }
        const scale = Math.min(2, 2048 / Math.max(width, height));
        const canvas = document.createElement('canvas');
        canvas.width = Math.max(1, Math.ceil(width * scale));
        canvas.height = Math.max(1, Math.ceil(height * scale));
        element.setAttribute('width', canvas.width);
        element.setAttribute('height', canvas.height);
        element.removeAttribute('style');
        const image = new Image();
        const loaded = new Promise((resolve, reject) => {
            image.onload = resolve;
            image.onerror = reject;
        });
        image.src = 'data:image/svg+xml;charset=utf-8,' +
            encodeURIComponent(new XMLSerializer().serializeToString(element));
        await loaded;
        canvas.getContext('2d').drawImage(image, 0, 0);
        return canvas.toDataURL('image/png');
    }

    if (inline) {
        const post = result => {
            const android = globalThis.remudaDiagram;
            if (android) android.submit(result);
            else (globalThis.chrome?.webview ?? globalThis.webkit?.messageHandlers?.ipc)
                ?.postMessage('diagram ' + result);
        };
        void rasterize(inline).then(post, () => post('error'));
        return;
    }

    async function render() {
        const blocks = [...document.querySelectorAll('pre > code.language-mermaid')];
        for (const [index, block] of blocks.slice(0, 12).entries()) {
            const source = block.textContent;
            const code = block.parentElement;
            try {
                if (source.length > limits.maxTextSize) throw new Error('Diagram too large');
                const { svg } = await renderer.render(`diagram-${nonce}-${index}`, source);
                const figure = document.createElement('figure');
                figure.className = 'remuda-diagram';
                figure.style.cssText = 'margin: 1em 0; overflow: auto';
                figure.innerHTML = svg;
                code.replaceWith(figure);
            } catch {
                code.dataset.diagramError = '';
                const note = document.createElement('small');
                note.textContent = 'Diagram could not be rendered.';
                code.before(note);
            }
        }
    }

    void render();
})();
