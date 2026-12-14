// The video stays in its original document and keeps the same media session.
// The script and saved attributes live in the per-document reading world.
(action => {
    const key = Symbol.for('bowser.video');
    const current = document[key];
    if (action === 'playing') return !!current && current.playing();
    if (action === 'pause') {
        current?.pause();
        return true;
    }
    if (action === 'exit') {
        current?.restore();
        return true;
    }
    if (current) return current.playing();
    const area = v => {
        if (v.paused || v.ended || v.readyState < 2 || v.disablePictureInPicture ||
            v.hasAttribute('disablepictureinpicture') || v.hasAttribute('popover') ||
            getComputedStyle(v).visibility !== 'visible') return 0;
        const r = v.getBoundingClientRect();
        return r.width * r.height;
    };
    let best = 0;
    let video;
    for (const v of document.querySelectorAll('video')) {
        const a = area(v);
        if (a > best) { best = a; video = v; }
    }
    if (!video || !video.showPopover) return false;
    if (action === 'probe') return true;

    const saved = new Map();
    function style(key, value) {
        const s = video.style;
        saved.set(key, [s.getPropertyValue(key), s.getPropertyPriority(key)]);
        s.setProperty(key, value, 'important');
    }
    function restore() {
        delete document[key];
        if (video.matches(':popover-open')) video.hidePopover();
        video.removeAttribute('popover');
        for (const [name, [value, priority]] of saved)
            video.style.setProperty(name, value, priority);
        window.removeEventListener('pagehide', restore);
    }
    try {
        // The top layer escapes ancestor clipping without removing the video
        // from its parent, which would otherwise stop some streaming players.
        video.setAttribute('popover', 'manual');
        style('position', 'fixed');
        for (const k of ['inset', 'margin', 'padding', 'border', 'min-width', 'min-height']) style(k, '0');
        for (const k of ['max-width', 'max-height', 'transform']) style(k, 'none');
        style('width', '100vw');
        style('height', '100vh');
        style('object-fit', 'contain');
        style('background-color', 'black');
        style('pointer-events', 'none');
        video.showPopover();
        if (!video.matches(':popover-open')) { restore(); return false; }
        document[key] = {
            restore, pause: () => video.pause(),
            playing: () => video.isConnected && video.matches(':popover-open') && !video.paused && !video.ended
        };
        window.addEventListener('pagehide', restore, { once: true });
        return true;
    } catch {
        restore();
        return false;
    }
})
