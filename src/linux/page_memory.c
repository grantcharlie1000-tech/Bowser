// A web process can read its own resident memory inside the WebKit sandbox.
// Only the browser requests the number. No website script API is registered.
#include <webkit/webkit-web-process-extension.h>
#include <stdio.h>
#include <unistd.h>

static gboolean measure(WebKitWebPage *page, WebKitUserMessage *request, gpointer data) {
    const char *name = "bowser.page_memory";
    if (g_strcmp0(webkit_user_message_get_name(request), name))
        return FALSE;

    unsigned long resident = 0;
    FILE *stats = fopen("/proc/self/statm", "r");
    if (stats) {
        if (fscanf(stats, "%*s %lu", &resident) != 1)
            resident = 0;
        fclose(stats);
    }
    long size = sysconf(_SC_PAGESIZE);
    guint64 bytes = size > 0 ? (guint64)resident * size : 0;
    WebKitUserMessage *reply = webkit_user_message_new(name, g_variant_new_uint64(bytes));
    webkit_user_message_send_reply(request, reply);
    return TRUE;
}

static void on_page(WebKitWebProcessExtension *extension, WebKitWebPage *page, gpointer data) {
    g_signal_connect(page, "user-message-received", G_CALLBACK(measure), NULL);
}

G_MODULE_EXPORT void webkit_web_process_extension_initialize(WebKitWebProcessExtension *extension) {
    g_signal_connect(extension, "page-created", G_CALLBACK(on_page), NULL);
}
