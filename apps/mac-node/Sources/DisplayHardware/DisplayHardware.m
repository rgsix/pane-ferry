#import "DisplayHardware.h"

// CoreGraphics exports these Objective-C classes without public SDK headers.
// Resolve the small ABI we use at runtime so other publishing still works on
// systems where virtual displays are unavailable.
@protocol PFDescriptor
@property(nonatomic, copy) NSString *name;
@property(nonatomic) unsigned int vendorID, productID, serialNum, maxPixelsWide, maxPixelsHigh;
@property(nonatomic) CGSize sizeInMillimeters;
@property(nonatomic, strong) dispatch_queue_t queue;
@end
@protocol PFDisplayMode
- (instancetype)initWithWidth:(NSUInteger)width height:(NSUInteger)height refreshRate:(double)rate;
@end
@protocol PFSettings
@property(nonatomic, copy) NSArray *modes;
@property(nonatomic) unsigned int hiDPI;
@end
@protocol PFDisplay
- (instancetype)initWithDescriptor:(id)descriptor;
- (BOOL)applySettings:(id)settings;
- (CGDirectDisplayID)displayID;
@end

@implementation PFExtensionDisplay {
    id<PFDisplay> _display;
}
+ (BOOL)available {
    Class descriptor = NSClassFromString(@"CGVirtualDisplayDescriptor");
    for (NSString *name in @[@"setName:", @"setVendorID:", @"setProductID:", @"setSerialNum:",
                              @"setMaxPixelsWide:", @"setMaxPixelsHigh:", @"setSizeInMillimeters:", @"setQueue:"]) {
        if (![descriptor instancesRespondToSelector:NSSelectorFromString(name)]) return NO;
    }
    Class display = NSClassFromString(@"CGVirtualDisplay");
    return [display instancesRespondToSelector:@selector(initWithDescriptor:)] &&
           [display instancesRespondToSelector:@selector(applySettings:)] &&
           [display instancesRespondToSelector:@selector(displayID)] &&
           [NSClassFromString(@"CGVirtualDisplayMode") instancesRespondToSelector:@selector(initWithWidth:height:refreshRate:)] &&
           [NSClassFromString(@"CGVirtualDisplaySettings") instancesRespondToSelector:@selector(setModes:)];
}
- (instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height refreshRate:(double)refreshRate {
    return [self initWithWidth:width height:height refreshRate:refreshRate hiDPI:NO];
}
- (BOOL)applyWidth:(unsigned int)width height:(unsigned int)height refreshRate:(double)rate hiDPI:(BOOL)hiDPI {
    @try {
        Class settingsClass = NSClassFromString(@"CGVirtualDisplaySettings");
        if (hiDPI && ![settingsClass instancesRespondToSelector:@selector(setHiDPI:)]) return NO;
        unsigned int scale = hiDPI ? 2 : 1;
        id mode = [(id<PFDisplayMode>)[NSClassFromString(@"CGVirtualDisplayMode") alloc]
                   initWithWidth:width / scale height:height / scale refreshRate:rate];
        if (!mode) return NO;
        id<PFSettings> settings = [settingsClass new];
        if (hiDPI) settings.hiDPI = 1;
        settings.modes = @[mode];
        if (![_display applySettings:settings]) return NO;
        _pixelWidth = width;
        _pixelHeight = height;
        _logicalWidth = width / scale;
        _logicalHeight = height / scale;
        _hiDPI = hiDPI;
        _configuredRefreshRate = rate;
        return YES;
    } @catch (NSException *exception) {
        return NO;
    }
}
- (instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height
                  refreshRate:(double)refreshRate hiDPI:(BOOL)hiDPI {
    return [self initWithWidth:width height:height refreshRate:refreshRate hiDPI:hiDPI
                          name:@"窗渡 PaneFerry" productID:1 serialNum:1];
}
- (instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height
                  refreshRate:(double)refreshRate hiDPI:(BOOL)hiDPI
                         name:(NSString *)name productID:(unsigned int)productID
                    serialNum:(unsigned int)serialNum {
    if (!(self = [super init]) || !PFExtensionDisplay.available || !width || !height ||
        (hiDPI && ((width | height) & 1))) return nil;
    @try {
        id<PFDescriptor> descriptor = [NSClassFromString(@"CGVirtualDisplayDescriptor") new];
        descriptor.name = name;
        descriptor.vendorID = 0x5046;
        descriptor.productID = productID;
        descriptor.serialNum = serialNum;
        descriptor.queue = dispatch_get_main_queue();
        descriptor.maxPixelsWide = width;
        descriptor.maxPixelsHigh = height;
        descriptor.sizeInMillimeters = CGSizeMake(width * 0.2646, height * 0.2646);
        _display = [(id<PFDisplay>)[NSClassFromString(@"CGVirtualDisplay") alloc] initWithDescriptor:descriptor];
        if (!_display) return nil;
        // Retry on the same output with fresh, standard settings.
        if (!(hiDPI && [self applyWidth:width height:height refreshRate:refreshRate hiDPI:YES]) &&
            ![self applyWidth:width height:height refreshRate:refreshRate hiDPI:NO]) return nil;
        if (![_display displayID]) return nil;
    } @catch (NSException *exception) {
        return nil;
    }
    return self;
}
- (CGDirectDisplayID)displayID { return [_display displayID]; }

- (BOOL)matchesMode:(CGDisplayModeRef)mode {
    return mode && CGDisplayModeGetPixelWidth(mode) == _pixelWidth &&
           CGDisplayModeGetPixelHeight(mode) == _pixelHeight &&
           CGDisplayModeGetWidth(mode) == _logicalWidth && CGDisplayModeGetHeight(mode) == _logicalHeight;
}

- (BOOL)selectMode {
    CGDirectDisplayID displayID = self.displayID;
    CGDisplayModeRef current = CGDisplayCopyDisplayMode(displayID);
    BOOL selected = [self matchesMode:current];
    if (current) CGDisplayModeRelease(current);
    if (selected) return YES;

    // applySettings: advertises modes. WindowServer can still select a
    // remembered 1x mode with the very same backing pixel dimensions.
    NSDictionary *options = @{(__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes:@YES};
    CFArrayRef modes = CGDisplayCopyAllDisplayModes(displayID, (__bridge CFDictionaryRef)options);
    if (!modes) return NO;
    for (CFIndex i = 0; i < CFArrayGetCount(modes); ++i) {
        CGDisplayModeRef mode = (CGDisplayModeRef)CFArrayGetValueAtIndex(modes, i);
        if (![self matchesMode:mode]) continue;
        if (CGDisplaySetDisplayMode(displayID, mode, NULL) == kCGErrorSuccess) {
            current = CGDisplayCopyDisplayMode(displayID);
            selected = [self matchesMode:current];
            if (current) CGDisplayModeRelease(current);
            break;
        }
    }
    CFRelease(modes);
    return selected;
}

- (BOOL)activateMode {
    CGDirectDisplayID displayID = self.displayID;
    if (!CGDisplayIsActive(displayID) || CGDisplayIsInMirrorSet(displayID)) return NO;
    if ([self selectMode]) return YES;
    return _hiDPI && [self applyWidth:_pixelWidth height:_pixelHeight refreshRate:_configuredRefreshRate hiDPI:NO]
                  && [self selectMode];
}
@end
