// A virtual display for the Mac host (VirtualScreen.swift), via CoreGraphics' private
// CGVirtualDisplay classes. They're looked up at run time, so a macOS without them only makes
// uulan_vd_create return NULL.
#ifndef UULAN_VIRTUAL_DISPLAY_H
#define UULAN_VIRTUAL_DISPLAY_H

#include <stdbool.h>
#include <stdint.h>

/// Makes a display of `pixel_w` x `pixel_h` pixels at `hz`, looking like half that size if
/// `hidpi`. Returns a handle for uulan_vd_destroy and sets *display_id and *actual_hz (if
/// non-NULL, the refresh rate that succeeded after 144 -> 120 -> 60 fallback); NULL if it can't
/// be made. The display comes online asynchronously. macOS remembers a display's arrangement and
/// resolution by vendor, product and serial: a different `serial` per size/rate keeps it from bringing
/// back another mode's, a different `product` per use another arrangement.
void *uulan_vd_create(const char *name, uint32_t pixel_w, uint32_t pixel_h, bool hidpi, uint32_t hz, uint32_t vendor,
                      uint32_t product, uint32_t serial, uint32_t *display_id, uint32_t *actual_hz);

/// Another size for it, in place: it stays where it is in the arrangement, with its windows and
/// what mirrors it. False: it stays as it was. The change comes asynchronously.
///
/// Back at the size it was made with, macOS would bring back the arrangement it had then, too: what
/// has mirrored it since is a desktop of its own again. Not if the rate is another: at `not_hz`
/// (0: none) it is 0.6 Hz lower (0.5 aren't enough).
bool uulan_vd_resize(void *handle, uint32_t pixel_w, uint32_t pixel_h, bool hidpi, uint32_t hz, uint32_t not_hz,
                     uint32_t *actual_hz);

/// Removes the display.
void uulan_vd_destroy(void *handle);

#endif
