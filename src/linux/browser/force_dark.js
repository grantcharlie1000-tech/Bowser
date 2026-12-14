// Run in Bowser's isolated script world. Preserve a site's own dark theme.
(() => {
    const key = Symbol.for('bowser.forceDark');
    window[key]?.();
    if (!document.documentElement) return;
    const dark = matchMedia('(prefers-color-scheme: dark)');
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(`
        html { color-scheme: only light !important; background-color: white; filter: invert(1) hue-rotate(180deg) !important; }
        :is(img, video, canvas, svg, iframe):not(svg *) { filter: invert(1) hue-rotate(180deg) !important; }
    `);

    function light(value) {
        const rgb = /^rgba?\(([^)]+)\)$/.exec(value);
        if (!rgb) return;
        const [r, g, b, alpha = 1] = rgb[1].split(',').map(Number);
        if (alpha >= 0.5) return r * .2126 + g * .7152 + b * .0722 > 128;
    }
    function clear() {
        if (document.adoptedStyleSheets.includes(sheet)) {
            document.adoptedStyleSheets = document.adoptedStyleSheets.filter(s => s !== sheet);
        }
    }
    function apply() {
        clear();
        const root = getComputedStyle(document.documentElement);
        const body = document.body ? getComputedStyle(document.body) : root;
        const needsDark = light(body.backgroundColor) ?? light(root.backgroundColor) ?? !light(body.color);
        if (needsDark) document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
    }
    window[key] = () => {
        clear();
        dark.removeEventListener('change', apply);
        delete window[key];
    };
    dark.addEventListener('change', apply);
    apply();
})();
