#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#import "uulan_virtual_display.h"

// What the private classes respond to (CoreGraphics, macOS 11+). Only for typing the messages:
// the classes themselves come from NSClassFromString.
@interface CGVirtualDisplayDescriptor : NSObject
@property (copy) NSString *name;
@property unsigned int maxPixelsWide;
@property unsigned int maxPixelsHigh;
@property CGSize sizeInMillimeters;
@property unsigned int serialNum;
@property unsigned int productID;
@property unsigned int vendorID;
@property CGPoint redPrimary;
@property CGPoint greenPrimary;
@property CGPoint bluePrimary;
@property CGPoint whitePoint;
- (void)setDispatchQueue:(dispatch_queue_t)queue;
@end

@interface CGVirtualDisplayMode : NSObject
- (instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height refreshRate:(double)refreshRate;
@end

@interface CGVirtualDisplaySettings : NSObject
@property (copy) NSArray *modes;
@property unsigned int hiDPI;
@end

@interface CGVirtualDisplay : NSObject
@property (readonly) CGDirectDisplayID displayID;
- (instancetype)initWithDescriptor:(CGVirtualDisplayDescriptor *)descriptor;
- (BOOL)applySettings:(CGVirtualDisplaySettings *)settings;
@end

// The largest a display can be, or become later.
enum { MAX_WIDE = 7680, MAX_HIGH = 4320 };

static BOOL apply(CGVirtualDisplay *display, uint32_t pixel_w, uint32_t pixel_h, bool hidpi, uint32_t hz, uint32_t not_hz,
                  uint32_t *actual_hz) {
    Class modeClass = NSClassFromString(@"CGVirtualDisplayMode");
    Class settingsClass = NSClassFromString(@"CGVirtualDisplaySettings");
    if (!modeClass || !settingsClass) return NO;
    // Only the mode wanted (macOS adds its scaled variants), so it's the one the display starts
    // in. With hiDPI the size is in points, backed by twice that.
    // Fall back from 144 Hz -> 120 Hz -> 60 Hz if a Mac rejects the higher refresh rate.
    uint32_t w = hidpi ? pixel_w / 2 : pixel_w, h = hidpi ? pixel_h / 2 : pixel_h;
    uint32_t rates[3] = { hz, 120, 60 };
    for (int i = 0; i < 3; i++) {
        uint32_t r = rates[i];
        if (i > 0 && r >= hz) continue;
        CGVirtualDisplaySettings *s = [[settingsClass alloc] init];
        s.modes = @[ [[modeClass alloc] initWithWidth:w height:h refreshRate:r == not_hz ? r - 0.6 : r] ];
        s.hiDPI = hidpi ? 1 : 0;
        if ([display applySettings:s]) {
            if (actual_hz) *actual_hz = r;
            return YES;
        }
    }
    return NO;
}

void *uulan_vd_create(const char *name, uint32_t pixel_w, uint32_t pixel_h, bool hidpi, uint32_t hz, uint32_t vendor,
                      uint32_t product, uint32_t serial, uint32_t *display_id, uint32_t *actual_hz) {
    @autoreleasepool {
        Class descClass = NSClassFromString(@"CGVirtualDisplayDescriptor");
        Class displayClass = NSClassFromString(@"CGVirtualDisplay");
        if (!descClass || !displayClass || pixel_w < 2 || pixel_h < 2) return NULL;

        static dispatch_queue_t queue;
        static dispatch_once_t once;
        dispatch_once(&once, ^{ queue = dispatch_queue_create("uulan.virtual-display", DISPATCH_QUEUE_SERIAL); });

        CGVirtualDisplayDescriptor *d = [[descClass alloc] init];
        [d setDispatchQueue:queue];
        d.name = [NSString stringWithUTF8String:name] ?: @"uulan";
        d.maxPixelsWide = MAX_WIDE;
        d.maxPixelsHigh = MAX_HIGH;
        // A plausible panel: ~110 ppi at 1x, ~220 ppi for HiDPI.
        double mmPerPixel = 25.4 / (hidpi ? 220.0 : 110.0);
        d.sizeInMillimeters = CGSizeMake(pixel_w * mmPerPixel, pixel_h * mmPerPixel);
        d.vendorID = vendor;
        d.productID = product;
        d.serialNum = serial;
        // sRGB primaries, D65.
        d.redPrimary = CGPointMake(0.64, 0.33);
        d.greenPrimary = CGPointMake(0.30, 0.60);
        d.bluePrimary = CGPointMake(0.15, 0.06);
        d.whitePoint = CGPointMake(0.3127, 0.3290);

        CGVirtualDisplay *display = [[displayClass alloc] initWithDescriptor:d];
        if (!display || display.displayID == 0) return NULL;
        if (!apply(display, pixel_w, pixel_h, hidpi, hz, 0, actual_hz)) return NULL;
        *display_id = display.displayID;
        return (__bridge_retained void *)display;
    }
}

bool uulan_vd_resize(void *handle, uint32_t pixel_w, uint32_t pixel_h, bool hidpi, uint32_t hz, uint32_t not_hz,
                     uint32_t *actual_hz) {
    if (!handle || pixel_w < 2 || pixel_h < 2) return false;
    @autoreleasepool {
        return apply((__bridge CGVirtualDisplay *)handle, pixel_w, pixel_h, hidpi, hz, not_hz, actual_hz);
    }
}

void uulan_vd_destroy(void *handle) {
    if (!handle) return;
    @autoreleasepool {
        CGVirtualDisplay *display = (__bridge_transfer CGVirtualDisplay *)handle;
        (void)display;
    }
}
