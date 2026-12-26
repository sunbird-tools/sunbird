// WebView document-start script. Only the embedded player's own responses change.
(() => {
    if (!["https://www.youtube.com", "https://www.youtube-nocookie.com"].includes(location.origin)
        || !location.pathname.startsWith("/embed/")) return;

    const proto = Response.prototype;
    const marker = Symbol.for("sunbird.youtube-adblock");
    if (proto[marker]) return;

    function filter(data) {
        let changed = false;
        const prefetch = data?.endpoint?.watchEndpoint?.unserializedPrefetchData;
        for (const player of [data, prefetch?.playerResponse]) {
            if (!player || typeof player !== "object") continue;
            for (const key of ["adSlots", "adPlacements", "playerAds"]) {
                if (Object.prototype.hasOwnProperty.call(player, key)) {
                    delete player[key];
                    changed = true;
                }
            }
        }
        return changed;
    }

    const player = location.origin + "/youtubei/v1/";
    const endpoints = new Set([player + "player", player + "navigation/resolve_url"]);
    for (const method of ["text", "json"]) {
        const read = proto[method];
        proto[method] = async function () {
            const value = await read.call(this);
            if (!endpoints.has(this.url.split(/[?#]/, 1)[0])) return value;
            if (method === "json") {
                filter(value);
                return value;
            }

            // Some text responses have YouTube's anti-XSSI prefix.
            const prefix = value.match(/^\)\]\}'\r?\n/)?.[0] ?? "";
            try {
                const parsed = JSON.parse(value.slice(prefix.length));
                if (filter(parsed)) return prefix + JSON.stringify(parsed);
            } catch {
                // Leave non-JSON error pages to the player.
            }
            return value;
        };
    }
    Object.defineProperty(proto, marker, { value: true });
})();
