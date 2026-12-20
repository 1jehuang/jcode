/*
 * headless.c
 * Offscreen headless EGL + OpenGL render-to-RGBA for kitty.
 *
 * Distributed under terms of the GPL3 license.
 */

#include "state.h"
#include "gpu.h"
#include "fonts.h"
#include "screen.h"
#include "monotonic.h"
#include <math.h>

extern PyTypeObject Screen_Type;

// Match the PTY's TIOCSWINSZ and the parser's image geometry to the real
// font, before the child writes its first byte. Do not upload any sprites
// here: there is no current EGL context until the final snapshot.
static PyObject *
headless_cell_size(PyObject *self UNUSED, PyObject *args) {
    double dpi;
    if (!PyArg_ParseTuple(args, "d", &dpi)) return NULL;
    if (!isfinite(dpi) || dpi < 36 || dpi > 384) {
        PyErr_SetString(PyExc_ValueError, "Unsupported headless DPI");
        return NULL;
    }
    FONTS_DATA_HANDLE fonts = load_fonts_data(OPT(font_size), dpi, dpi);
    if (!fonts) {
        if (!PyErr_Occurred()) PyErr_SetString(PyExc_RuntimeError, "Failed to measure the terminal font");
        return NULL;
    }
    return Py_BuildValue("II", (unsigned)fonts->fcm.cell_width, (unsigned)fonts->fcm.cell_height);
}

static PyObject*
render_screen_headless(PyObject *self UNUSED, PyObject *args) {
    const char *driver_path = NULL;
    PyObject *screen_obj = NULL;
    PyObject *load_programs = NULL;
    unsigned int cols = 0, rows = 0;
    double xdpi = 192.0, ydpi = 192.0;

    if (!PyArg_ParseTuple(
            args, "sO!OII|dd",
            &driver_path,
            &Screen_Type, &screen_obj,
            &load_programs,
            &cols, &rows,
            &xdpi, &ydpi)) {
        return NULL;
    }

    Screen *screen = (Screen *)screen_obj;
    if (!cols || !rows || cols != screen->columns || rows != screen->lines ||
        !isfinite(xdpi) || !isfinite(ydpi) || xdpi < 36 || ydpi < 36 || xdpi > 384 || ydpi > 384) {
        PyErr_SetString(PyExc_ValueError, "Invalid headless screen geometry or DPI");
        return NULL;
    }

    // The driver, font atlas, and shader bindings are process-global. Never
    // allow the next side of a comparison to inherit the first one's state.
    static bool rendered = false;
    if (rendered || gpu_driver.initialized) {
        PyErr_SetString(PyExc_RuntimeError, "Use a fresh process for each headless frame");
        return NULL;
    }
    rendered = true;
    const char *err = load_gpu_driver(driver_path, false, GPU_RENDERER_ANY);
    if (err) {
        PyErr_Format(PyExc_RuntimeError, "load_gpu_driver failed: %s", err);
        return NULL;
    }

    // Load real kitty font group (respecting font_family, font_size, text_composition_strategy, etc.)
    FONTS_DATA_HANDLE fonts_data = load_fonts_data(OPT(font_size), xdpi, ydpi);
    if (!fonts_data) {
        if (!PyErr_Occurred()) PyErr_SetString(PyExc_RuntimeError, "load_fonts_data failed");
        return NULL;
    }

    unsigned int cell_w = fonts_data->fcm.cell_width;
    unsigned int cell_h = fonts_data->fcm.cell_height;
    if (!cell_w || !cell_h || cols > 8192 / cell_w || rows > 8192 / cell_h) {
        PyErr_SetString(PyExc_ValueError, "Headless surface exceeds the 8192px limit");
        return NULL;
    }
    unsigned int width_px = cols * cell_w;
    unsigned int height_px = rows * cell_h;

    GPUNativeWindow native = {
        .platform = GPU_PLATFORM_WAYLAND,
        .display = NULL,
        .handle = NULL,
    };
    GPUSurfaceConfig surface_config = {
        .srgb = false,
        .transparent = false,
    };
    gpu_surface_t gpu_surface = gpu_surface_create(&native, &surface_config, width_px, height_px);
    if (!gpu_surface || !gpu_make_surface_current(gpu_surface)) {
        if (gpu_surface) gpu_surface_destroy(gpu_surface);
        PyErr_SetString(PyExc_RuntimeError, "Failed to create or bind headless EGL pbuffer surface");
        return NULL;
    }

    bool first_init = !gpu_driver.initialized;
    if (first_init) {
        if (!initialize_gpu()) {
            gpu_surface_destroy(gpu_surface);
            PyErr_SetString(PyExc_RuntimeError, "initialize_gpu failed");
            return NULL;
        }
        PyObject *ret = PyObject_CallNoArgs(load_programs);
        if (!ret) {
            gpu_surface_destroy(gpu_surface);
            return NULL;
        }
        Py_DECREF(ret);
    }

    // Build an OSWindow for rendering
    bind_shader_globals_to_current_context();
    OSWindow *os_window = add_os_window();
    if (!os_window) {
        gpu_surface_destroy(gpu_surface);
        PyErr_SetString(PyExc_RuntimeError, "add_os_window failed");
        return NULL;
    }
    os_window->gpu_surface = gpu_surface;
    os_window->fonts_data = fonts_data;
    os_window->viewport_width = (int)width_px;
    os_window->viewport_height = (int)height_px;
    os_window->viewport_x_ratio = 2.0 / (double)width_px;
    os_window->viewport_y_ratio = 2.0 / (double)height_px;
    os_window->background_opacity.alpha = 1.0f;
    os_window->background_opacity.supports_transparency = false;
    os_window->is_focused = true;
    os_window->render_calls = 1;
    send_prerendered_sprites_for_window(os_window);

    // Prepare Window + WindowRenderData covering the full viewport
    Window win = {0};
    win.visible = true;
    win.render_data.screen = screen;
    win.render_data.vao_idx = create_cell_vao();
    win.render_data.geometry.left = 0;
    win.render_data.geometry.top = 0;
    win.render_data.geometry.right = width_px;
    win.render_data.geometry.bottom = height_px;

    // Bind viewport, blank with configured background, upload cells+graphics+fonts, and render
    gpu_set_viewport(0, 0, (int)width_px, (int)height_px);
    blank_canvas(1.0f, OPT(background), true);
    screen->reload_all_gpu_data = true;
    send_cell_data_to_gpu(win.render_data.vao_idx, screen, os_window);
    monotonic_t now = monotonic();
    draw_cells(&win.render_data, os_window, true, false, true, &win, NULL, now);

    // Read RGBA pixels using kitty's own screenshot helper (handles sRGB & Y-flip)
    Region region = { .left = 0, .top = 0, .right = width_px, .bottom = height_px };
    unsigned int out_w = width_px, out_h = height_px;
    PyObject *pixels = PyBytes_FromStringAndSize(NULL, (Py_ssize_t)4 * width_px * height_px);
    if (!pixels) {
        remove_vao(win.render_data.vao_idx);
        gpu_surface_destroy(gpu_surface);
        os_window->gpu_surface = 0;
        return NULL;
    }
    take_screenshot_of_rectangular_region(
        os_window, region, (unsigned char *)PyBytes_AS_STRING(pixels), &out_w, &out_h, true);

    remove_vao(win.render_data.vao_idx);
    gpu_make_surface_current(0);
    gpu_surface_destroy(gpu_surface);
    os_window->gpu_surface = 0;

    return Py_BuildValue("(NII)", pixels, out_w, out_h);
}

static PyMethodDef module_methods[] = {
    {"headless_cell_size", (PyCFunction)headless_cell_size, METH_VARARGS,
     "Measure PTY cell geometry without a window or GL context."},
    {"render_screen_headless", (PyCFunction)render_screen_headless, METH_VARARGS,
     "Render a kitty Screen to an RGBA bytes buffer headlessly via EGL pbuffer."},
    {NULL, NULL, 0, NULL}
};

bool
init_headless(PyObject *module) {
    if (PyModule_AddFunctions(module, module_methods) != 0) return false;
    return true;
}
