// Only installed in the protected account's dedicated profile. Leave the
// user's choice of Firefox extensions and their unlock policy untouched.
user_pref("browser.aboutwelcome.enabled", false);
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("browser.startup.page", 0);
user_pref("browser.sessionstore.resume_from_crash", false);
user_pref("browser.sessionstore.privacy_level", 2);
user_pref("browser.formfill.enable", false);
user_pref("browser.urlbar.suggest.searches", false);
user_pref("browser.search.suggest.enabled", false);
user_pref("browser.tabs.warnOnClose", false);
user_pref("browser.link.open_newwindow", 3);
user_pref("browser.link.open_newwindow.restriction", 0);
user_pref("datareporting.healthreport.uploadEnabled", false);
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("signon.rememberSignons", false);
user_pref("dom.security.https_only_mode", true);
user_pref("dom.disable_open_during_load", true);
user_pref("full-screen-api.enabled", false);
user_pref("extensions.autoDisableScopes", 15);
user_pref("extensions.enabledScopes", 1);
user_pref("devtools.debugger.remote-enabled", false);
user_pref("accessibility.force_disabled", -1);
// Keep frame-bound taps stable in the absence of meaningful page changes.
user_pref("ui.prefersReducedMotion", 1);
user_pref("ui.caretBlinkTime", 0);
