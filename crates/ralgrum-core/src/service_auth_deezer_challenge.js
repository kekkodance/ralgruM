(() => {
    // Deezer's Akamai challenge runs inside the www.deezer.com/pages/akamai.html
    // iframe. Over HTTP/2 the challenge endpoint rotates sec_cpt on every
    // response, while the obfuscated script keeps solving with the prefix it
    // first read, so verification eventually fails. Pin the value this frame
    // observes to the one it loaded with and restore it before each /_sec/
    // request, reproducing the stable HTTP/1.1 flow. The top-level frame is
    // intentionally untouched so it can use the newest server cookie afterward.
    try {
        if (!/(^|\.)deezer\.com$/.test(location.hostname)) return;
        if (location.pathname.indexOf('/pages/akamai.html') !== 0) return;
        if (window.__ralgrumDeezerSecCptShim) return;
        Object.defineProperty(window, '__ralgrumDeezerSecCptShim', {
            value: 1,
            configurable: false,
            enumerable: false,
            writable: false
        });
        let proto = Document.prototype;
        let descriptor = null;
        while (proto && !descriptor) {
            descriptor = Object.getOwnPropertyDescriptor(proto, 'cookie');
            if (!descriptor
                || typeof descriptor.get !== 'function'
                || typeof descriptor.set !== 'function') {
                descriptor = null;
                proto = Object.getPrototypeOf(proto);
            }
        }
        if (!descriptor) return;
        const nativeGet = descriptor.get;
        const nativeSet = descriptor.set;
        let original = '';
        const parseSecCpt = (raw) => {
            for (const part of String(raw || '').split(';')) {
                const item = part.replace(/^\s+/, '');
                if (item.indexOf('sec_cpt=') === 0) {
                    const value = item.slice(8);
                    if (value && value.indexOf('~') !== -1) return value;
                }
            }
            return '';
        };
        const rawCookie = () => nativeGet.call(document);
        const capture = () => {
            if (original) return;
            const current = parseSecCpt(rawCookie());
            if (current) original = current;
        };
        const mask = (raw) => {
            if (!original) return raw;
            const parts = String(raw || '')
                .split(/\s*;\s*/)
                .filter((part) => part.length > 0);
            let replaced = false;
            const out = parts.map((part) => {
                if (part.indexOf('sec_cpt=') === 0) {
                    replaced = true;
                    return 'sec_cpt=' + original;
                }
                return part;
            });
            if (!replaced) out.push('sec_cpt=' + original);
            return out.join('; ');
        };
        const restore = () => {
            capture();
            if (!original) return;
            try {
                nativeSet.call(
                    document,
                    'sec_cpt=' + original + '; Domain=.deezer.com; Path=/; Max-Age=7200'
                );
            } catch (_) {}
        };
        const isChallengeRequest = (url) => String(url || '').indexOf('/_sec/') !== -1;
        const installCookieProperty = (target) => {
            try {
                Object.defineProperty(target, 'cookie', {
                    configurable: true,
                    enumerable: descriptor.enumerable,
                    get() {
                        capture();
                        return mask(nativeGet.call(this));
                    },
                    set(value) {
                        return nativeSet.call(this, value);
                    }
                });
                return true;
            } catch (_) {
                return false;
            }
        };
        if (!installCookieProperty(proto)) installCookieProperty(document);
        capture();
        let attempts = 0;
        const timer = setInterval(() => {
            capture();
            attempts += 1;
            if (original || attempts >= 2400) clearInterval(timer);
        }, 25);
        try {
            addEventListener('pagehide', () => clearInterval(timer), { once: true });
        } catch (_) {}
        try {
            const open = XMLHttpRequest.prototype.open;
            const send = XMLHttpRequest.prototype.send;
            XMLHttpRequest.prototype.open = function(method, url) {
                try {
                    this.__ralgrumSecUrl = String(url || '');
                } catch (_) {}
                return open.apply(this, arguments);
            };
            XMLHttpRequest.prototype.send = function() {
                try {
                    if (isChallengeRequest(this.__ralgrumSecUrl)) restore();
                } catch (_) {}
                return send.apply(this, arguments);
            };
        } catch (_) {}
        try {
            if (typeof window.fetch === 'function') {
                const nativeFetch = window.fetch;
                window.fetch = function(input) {
                    try {
                        const url = String(
                            input && input.url !== undefined ? input.url : input
                        );
                        if (isChallengeRequest(url)) restore();
                    } catch (_) {}
                    return nativeFetch.apply(this, arguments);
                };
            }
        } catch (_) {}
        try {
            if (navigator.sendBeacon) {
                const nativeBeacon = navigator.sendBeacon;
                navigator.sendBeacon = function(url) {
                    try {
                        if (isChallengeRequest(url)) restore();
                    } catch (_) {}
                    return nativeBeacon.apply(this, arguments);
                };
            }
        } catch (_) {}
    } catch (_) {}
})();
