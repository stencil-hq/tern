#pragma once

#include <stdbool.h>
#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

// Borrowed UTF-8 strings. Copy before returning.
void stencil_ohos_init(const char *files_dir, const char *cache_dir, void (*on_failure)(void));
void stencil_ohos_locale(const char *language, bool clock24);
void stencil_ohos_config(float density, float font_scale, bool dark);
void stencil_ohos_foreground(bool active);
// Physical pixels. Keyboard overlaps the bottom safe area, use max(bottom, keyboard).
void stencil_ohos_insets(uint32_t left, uint32_t top, uint32_t right, uint32_t bottom, uint32_t keyboard);

// Retain the borrowed OHNativeWindow before returning from the create callback.
void stencil_ohos_surface_created(void *window, uint32_t width, uint32_t height);
void stencil_ohos_surface_changed(void *window, uint32_t width, uint32_t height);
void stencil_ohos_surface_destroyed(void *window);

// XComponent down=0, up=1, move=2, cancel=3. Local pixels, monotonic nanoseconds.
typedef struct { int32_t id; float x, y; } TouchPoint;
void stencil_ohos_touch(void *window, int32_t action, const TouchPoint *points, size_t count, int64_t time_ns);
// Post-IME ArkUI keys. Ctrl=1, Shift=2, Alt=4, Meta=8.
bool stencil_ohos_key(int32_t device, int32_t code, bool down, uint32_t modifiers,
                      uint32_t unicode, bool caps, bool num);
void stencil_ohos_window_focus(bool focused);
void stencil_ohos_keyboard(uint32_t start, uint32_t end, uint32_t duration, int32_t curve,
                          double a, double b, double c, double d);
void stencil_ohos_keyboard_end(bool showing, uint32_t height);
bool stencil_ohos_back(void);
void stencil_ohos_low_memory(void);

#ifdef __cplusplus
}
#endif
