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

// Only inspect the text of a selection when WebKit requests a menu for it.
// Use the frame under the pointer, in a world with no page-defined functions.
static gboolean menu_details(WebKitWebPage *page, WebKitContextMenu *menu,
                             WebKitWebHitTestResult *hit, gpointer data) {
    gboolean editable = webkit_web_hit_test_result_context_is_editable(hit);
    gboolean selected = webkit_web_hit_test_result_context_is_selection(hit);
    if (!selected && !editable)
        return FALSE;

    WebKitScriptWorld *world = data;
    g_autoptr(JSCValue) node = webkit_web_hit_test_result_get_js_node(hit, world);
    if (!node)
        return FALSE;
    JSCContext *ctx = jsc_value_get_context(node);
    g_autoptr(JSCValue) safe = jsc_context_evaluate(ctx,
        "document.activeElement?.type !== 'password'", -1);
    if (!safe || !jsc_value_to_boolean(safe))
        return FALSE;
    g_autofree gchar *text = NULL;
    if (selected) {
        g_autoptr(JSCValue) value = jsc_context_evaluate(ctx,
            "String(getSelection() || '').slice(0, 4096)", -1);
        if (value && jsc_value_is_string(value))
            text = jsc_value_to_string(value);
    }
    webkit_context_menu_set_user_data(menu, g_variant_new("(bs)", editable, text ? text : ""));
    return FALSE;
}

static void on_page(WebKitWebProcessExtension *extension, WebKitWebPage *page, gpointer data) {
    g_signal_connect(page, "context-menu", G_CALLBACK(menu_details), data);
    g_signal_connect(page, "user-message-received", G_CALLBACK(measure), NULL);
}

G_MODULE_EXPORT void webkit_web_process_extension_initialize(WebKitWebProcessExtension *extension) {
    WebKitScriptWorld *world = webkit_script_world_new();
    g_object_set_data_full(G_OBJECT(extension), "bowser-menu", world, g_object_unref);
    g_signal_connect(extension, "page-created", G_CALLBACK(on_page), world);
}
