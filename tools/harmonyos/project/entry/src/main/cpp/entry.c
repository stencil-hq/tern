#define _POSIX_C_SOURCE 200809L
#include "stencil.h"
#include <ace/xcomponent/native_interface_xcomponent.h>
#include <limits.h>
#include <napi/native_api.h>
#include <pthread.h>
#include <string.h>

static void surface_created(OH_NativeXComponent *component, void *window) {
    uint64_t width, height;
    if (OH_NativeXComponent_GetXComponentSize(component, window, &width, &height) == 0 &&
        width <= UINT32_MAX && height <= UINT32_MAX) {
        stencil_ohos_surface_created(window, (uint32_t)width, (uint32_t)height);
    }
}

static void surface_changed(OH_NativeXComponent *component, void *window) {
    uint64_t width, height;
    if (OH_NativeXComponent_GetXComponentSize(component, window, &width, &height) == 0 &&
        width <= UINT32_MAX && height <= UINT32_MAX) {
        stencil_ohos_surface_changed(window, (uint32_t)width, (uint32_t)height);
    }
}

static void surface_destroyed(OH_NativeXComponent *component, void *window) {
    (void)component;
    stencil_ohos_surface_destroyed(window);
}

static void touch(OH_NativeXComponent *component, void *window) {
    OH_NativeXComponent_TouchEvent event;
    if (OH_NativeXComponent_GetTouchEvent(component, window, &event) != 0 ||
        event.type > OH_NATIVEXCOMPONENT_CANCEL || event.numPoints > OH_NATIVE_XCOMPONENT_MAX_TOUCH_POINTS_NUMBER) {
        return;
    }
    TouchPoint points[OH_NATIVE_XCOMPONENT_MAX_TOUCH_POINTS_NUMBER] = {
        {event.id, event.x, event.y}
    };
    size_t count = 1;
    if (event.type == OH_NATIVEXCOMPONENT_MOVE) {
        for (uint32_t i = 0; i < event.numPoints && count < OH_NATIVE_XCOMPONENT_MAX_TOUCH_POINTS_NUMBER; ++i) {
            const OH_NativeXComponent_TouchPoint *point = &event.touchPoints[i];
            if (point->id != event.id && point->isPressed) {
                points[count++] = (TouchPoint){point->id, point->x, point->y};
            }
        }
    }
    stencil_ohos_touch(window, (int32_t)event.type, points, count, event.timeStamp);
}

static napi_value key(napi_env env, napi_callback_info info) {
    napi_value args[7], result;
    size_t argc = 7;
    int32_t device, code;
    uint32_t modifiers, unicode;
    bool down, caps, num;
    if (napi_get_cb_info(env, info, &argc, args, NULL, NULL) != napi_ok || argc != 7 ||
        napi_get_value_int32(env, args[0], &device) != napi_ok ||
        napi_get_value_int32(env, args[1], &code) != napi_ok ||
        napi_get_value_bool(env, args[2], &down) != napi_ok ||
        napi_get_value_uint32(env, args[3], &modifiers) != napi_ok ||
        napi_get_value_uint32(env, args[4], &unicode) != napi_ok ||
        napi_get_value_bool(env, args[5], &caps) != napi_ok ||
        napi_get_value_bool(env, args[6], &num) != napi_ok) {
        napi_throw_type_error(env, NULL, "Expected a hardware key event");
        return NULL;
    }
    bool handled = stencil_ohos_key(device, code, down, modifiers, unicode, caps, num);
    return napi_get_boolean(env, handled, &result) == napi_ok ? result : NULL;
}

static napi_value keyboard(napi_env env, napi_callback_info info) {
    napi_value args[8];
    size_t argc = 8;
    uint32_t start, end, duration;
    int32_t curve;
    double p[4];
    if (napi_get_cb_info(env, info, &argc, args, NULL, NULL) != napi_ok || argc != 8 ||
        napi_get_value_uint32(env, args[0], &start) != napi_ok ||
        napi_get_value_uint32(env, args[1], &end) != napi_ok ||
        napi_get_value_uint32(env, args[2], &duration) != napi_ok ||
        napi_get_value_int32(env, args[3], &curve) != napi_ok) {
        napi_throw_type_error(env, NULL, "Expected a keyboard transition");
        return NULL;
    }
    for (size_t i = 0; i < 4; ++i) {
        if (napi_get_value_double(env, args[4 + i], &p[i]) != napi_ok) {
            napi_throw_type_error(env, NULL, "Expected keyboard curve parameters");
            return NULL;
        }
    }
    stencil_ohos_keyboard(start, end, duration, curve, p[0], p[1], p[2], p[3]);
    return NULL;
}

static napi_value keyboard_end(napi_env env, napi_callback_info info) {
    napi_value args[2];
    size_t argc = 2;
    bool showing;
    uint32_t height;
    if (napi_get_cb_info(env, info, &argc, args, NULL, NULL) == napi_ok && argc == 2 &&
        napi_get_value_bool(env, args[0], &showing) == napi_ok &&
        napi_get_value_uint32(env, args[1], &height) == napi_ok) {
        stencil_ohos_keyboard_end(showing, height);
    }
    return NULL;
}

static napi_value window_focus(napi_env env, napi_callback_info info) {
    napi_value arg;
    size_t argc = 1;
    bool focused;
    if (napi_get_cb_info(env, info, &argc, &arg, NULL, NULL) == napi_ok && argc == 1 &&
        napi_get_value_bool(env, arg, &focused) == napi_ok) {
        stencil_ohos_window_focus(focused);
    }
    return NULL;
}

static bool read_string(napi_env env, napi_value value, char *buffer) {
    size_t len, written;
    return napi_get_value_string_utf8(env, value, NULL, 0, &len) == napi_ok &&
           len > 0 && len < PATH_MAX &&
           napi_get_value_string_utf8(env, value, buffer, PATH_MAX, &written) == napi_ok &&
           written == len && !memchr(buffer, '\0', len);
}

static pthread_mutex_t failure_lock = PTHREAD_MUTEX_INITIALIZER;
static napi_threadsafe_function failure_handler;
static napi_env failure_env;

static void startup_failed(void) {
    pthread_mutex_lock(&failure_lock);
    if (failure_handler) {
        napi_call_threadsafe_function(failure_handler, NULL, napi_tsfn_nonblocking);
    }
    pthread_mutex_unlock(&failure_lock);
}

static void release_handler(void *env) {
    pthread_mutex_lock(&failure_lock);
    napi_threadsafe_function previous = NULL;
    if (failure_env == env) {
        previous = failure_handler;
        failure_handler = NULL;
        failure_env = NULL;
    }
    pthread_mutex_unlock(&failure_lock);
    if (previous) {
        napi_release_threadsafe_function(previous, napi_tsfn_abort);
    }
}

static napi_value unbind(napi_env env, napi_callback_info info) {
    (void)info;
    pthread_mutex_lock(&failure_lock);
    bool bound = failure_env == env;
    pthread_mutex_unlock(&failure_lock);
    if (bound) {
        napi_remove_env_cleanup_hook(env, release_handler, env);
        release_handler(env);
    }
    return NULL;
}

static napi_value init(napi_env env, napi_callback_info info) {
    napi_value args[3], name;
    size_t argc = 3;
    char files[PATH_MAX], cache[PATH_MAX];
    if (napi_get_cb_info(env, info, &argc, args, NULL, NULL) != napi_ok || argc != 3 ||
        !read_string(env, args[0], files) || !read_string(env, args[1], cache)) {
        napi_throw_type_error(env, NULL, "Expected directories and a failure handler");
        return NULL;
    }
    napi_threadsafe_function handler;
    if (napi_create_string_utf8(env, "Stencil startup", NAPI_AUTO_LENGTH, &name) != napi_ok ||
        napi_create_threadsafe_function(env, args[2], NULL, name, 1, 1, NULL, NULL, NULL, NULL,
                                        &handler) != napi_ok) {
        napi_throw_error(env, NULL, "Cannot bind the startup handler");
        return NULL;
    }
    unbind(env, info);
    if (napi_add_env_cleanup_hook(env, release_handler, env) != napi_ok) {
        napi_release_threadsafe_function(handler, napi_tsfn_abort);
        napi_throw_error(env, NULL, "Cannot register startup cleanup");
        return NULL;
    }
    pthread_mutex_lock(&failure_lock);
    failure_env = env;
    failure_handler = handler;
    pthread_mutex_unlock(&failure_lock);
    stencil_ohos_init(files, cache, startup_failed);
    return NULL;
}

static napi_value locale(napi_env env, napi_callback_info info) {
    napi_value args[2];
    size_t count = 2;
    char language[PATH_MAX];
    bool clock24;
    if (napi_get_cb_info(env, info, &count, args, NULL, NULL) == napi_ok && count == 2 &&
        read_string(env, args[0], language) && napi_get_value_bool(env, args[1], &clock24) == napi_ok) {
        stencil_ohos_locale(language, clock24);
    }
    return NULL;
}

static napi_value config(napi_env env, napi_callback_info info) {
    napi_value args[3];
    size_t argc = 3;
    double density, scale;
    bool dark;
    if (napi_get_cb_info(env, info, &argc, args, NULL, NULL) != napi_ok || argc != 3 ||
        napi_get_value_double(env, args[0], &density) != napi_ok ||
        napi_get_value_double(env, args[1], &scale) != napi_ok ||
        napi_get_value_bool(env, args[2], &dark) != napi_ok) {
        napi_throw_type_error(env, NULL, "Expected density, font scale and color mode");
        return NULL;
    }
    stencil_ohos_config((float)density, (float)scale, dark);
    return NULL;
}

static napi_value foreground(napi_env env, napi_callback_info info) {
    napi_value arg;
    size_t argc = 1;
    bool active;
    if (napi_get_cb_info(env, info, &argc, &arg, NULL, NULL) != napi_ok || argc != 1 ||
        napi_get_value_bool(env, arg, &active) != napi_ok) {
        napi_throw_type_error(env, NULL, "Expected foreground state");
        return NULL;
    }
    stencil_ohos_foreground(active);
    return NULL;
}

static napi_value insets(napi_env env, napi_callback_info info) {
    napi_value args[5];
    size_t argc = 5;
    uint32_t px[5];
    if (napi_get_cb_info(env, info, &argc, args, NULL, NULL) != napi_ok || argc != 5) {
        napi_throw_type_error(env, NULL, "Expected four safe area insets and keyboard height");
        return NULL;
    }
    for (size_t i = 0; i < argc; ++i) {
        if (napi_get_value_uint32(env, args[i], &px[i]) != napi_ok) {
            napi_throw_type_error(env, NULL, "Expected pixels");
            return NULL;
        }
    }
    stencil_ohos_insets(px[0], px[1], px[2], px[3], px[4]);
    return NULL;
}

static napi_value low_memory(napi_env env, napi_callback_info info) {
    (void)env;
    (void)info;
    stencil_ohos_low_memory();
    return NULL;
}

static napi_value back(napi_env env, napi_callback_info info) {
    (void)info;
    napi_value result;
    return napi_get_boolean(env, stencil_ohos_back(), &result) == napi_ok ? result : NULL;
}

static napi_value register_entry(napi_env env, napi_value exports) {
    static OH_NativeXComponent_Callback callbacks = {
        .OnSurfaceCreated = surface_created,
        .OnSurfaceChanged = surface_changed,
        .OnSurfaceDestroyed = surface_destroyed,
        .DispatchTouchEvent = touch,
    };
    napi_value object;
    bool has_component;
    if (napi_has_named_property(env, exports, OH_NATIVE_XCOMPONENT_OBJ, &has_component) != napi_ok) {
        return NULL;
    }
    if (has_component) {
        void *component;
        if (napi_get_named_property(env, exports, OH_NATIVE_XCOMPONENT_OBJ, &object) != napi_ok ||
            napi_unwrap(env, object, &component) != napi_ok || !component ||
            OH_NativeXComponent_RegisterCallback(component, &callbacks) != 0 ||
            OH_NativeXComponent_SetNeedSoftKeyboard(component, true) != 0) {
            napi_throw_error(env, NULL, "Could not register Stencil XComponent");
            return NULL;
        }
    }
    const napi_property_descriptor methods[] = {
        { .utf8name = "key", .method = key },
        { .utf8name = "windowFocus", .method = window_focus },
        { .utf8name = "keyboard", .method = keyboard },
        { .utf8name = "keyboardEnd", .method = keyboard_end },
        { .utf8name = "lowMemory", .method = low_memory },
        { .utf8name = "locale", .method = locale },
        { .utf8name = "init", .method = init },
        { .utf8name = "unbind", .method = unbind },
        { .utf8name = "config", .method = config },
        { .utf8name = "foreground", .method = foreground },
        { .utf8name = "insets", .method = insets },
        { .utf8name = "back", .method = back },
    };
    if (napi_define_properties(env, exports, sizeof(methods) / sizeof(methods[0]), methods) != napi_ok) {
        napi_throw_error(env, NULL, "Could not export Stencil methods");
        return NULL;
    }
    return exports;
}

NAPI_MODULE(entry, register_entry)
