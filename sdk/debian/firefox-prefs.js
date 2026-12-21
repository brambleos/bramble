pref("widget.wayland.fractional-scale.enabled", true);
// The desktop draws every window's title bar and its three buttons, and tells the browser so
// (server-side decoration). Tabs in the title bar would draw a second set beside the tabs.
pref("browser.tabs.inTitlebar", 0);

// Video is decoded on the CPU here: there is no hardware decoder in this browser. YouTube sends
// AV1 or VP9 to a browser that offers them, and in software both cost several times what H.264
// costs (AV1 most). Without WebM streams and AV1 it sends H.264, up to 1080p, which the browser's
// ffmpeg decodes with its assembly paths on every core. Plain WebM files still play.
pref("media.av1.enabled", false);
pref("media.mediasource.webm.enabled", false);
