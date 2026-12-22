// Bramble's defaults for Thunderbird, read after its own. They are defaults only: whatever the
// user changes in Settings goes to the profile and wins.

// The desktop draws the title bar and its three buttons.
pref("mail.tabs.drawInTitlebar", false);
pref("browser.tabs.inTitlebar", 0);
pref("widget.wayland.fractional-scale.enabled", true);

// Drawing and processes: there is no GPU under the Wayland bridge, and one content process is
// enough for mail.
pref("gfx.webrender.software", true);
pref("layers.acceleration.disabled", true);
pref("media.hardware-video-decoding.enabled", false);
pref("dom.ipc.processCount", 1);
pref("dom.ipc.processPrelaunch.enabled", false);
pref("dom.ipc.forkserver.enable", false);
pref("fission.autostart", false);
pref("toolkit.cosmeticAnimations.enabled", false);
pref("general.smoothScroll", false);

// pkg updates the program. Nothing is sent or fetched that the user did not ask for: no telemetry,
// no appeals, no start page, no "what's new" tab.
pref("mailnews.start_page.enabled", false);
pref("mailnews.start_page_override.mstone", "ignore");
pref("mail.rights.version", 1);
pref("mail.inappnotifications.enabled", false);
pref("datareporting.policy.dataSubmissionEnabled", false);
pref("datareporting.policy.dataSubmissionPolicyBypassNotification", true);
pref("datareporting.healthreport.uploadEnabled", false);
pref("toolkit.telemetry.enabled", false);
pref("toolkit.telemetry.unified", false);
pref("toolkit.telemetry.archive.enabled", false);
pref("toolkit.telemetry.newProfilePing.enabled", false);
pref("toolkit.telemetry.firstShutdownPing.enabled", false);
pref("toolkit.telemetry.shutdownPingSender.enabled", false);
pref("toolkit.telemetry.updatePing.enabled", false);
pref("toolkit.telemetry.bhrPing.enabled", false);
pref("browser.region.update.enabled", false);
pref("browser.region.network.url", "");
pref("extensions.systemAddon.update.enabled", false);
pref("extensions.getAddons.cache.enabled", false);
pref("network.captive-portal-service.enabled", false);
pref("network.connectivity-service.enabled", false);
pref("network.prefetch-next", false);
pref("network.dns.disablePrefetch", true);

// The session is written this often (milliseconds); every write is work for the card.
pref("browser.sessionstore.interval", 600000);
