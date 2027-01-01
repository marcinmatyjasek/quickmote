// Only loaded by the private Quickmote kiosk when the viewer draws the pointer.
#include <libweston/libweston.h>
#include <libweston/version.h>

WL_EXPORT int wet_module_init(struct weston_compositor *compositor, int *argc, char *argv[])
{
    int major, minor, micro;
    weston_version(&major, &minor, &micro);
    if (major != WESTON_VERSION_MAJOR)
        return -1;

    // X11 capture sees Wayland cursor surfaces as ordinary pixels, including
    // custom browser cursors. Keep pointer input and hide just their layer.
    weston_layer_unset_position(&compositor->cursor_layer);
    return 0;
}
