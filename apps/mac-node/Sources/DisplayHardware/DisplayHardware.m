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
    if (!(self = [super init]) || !PFExtensionDisplay.available) return nil;
    @try {
        id<PFDescriptor> descriptor = [NSClassFromString(@"CGVirtualDisplayDescriptor") new];
        descriptor.name = @"窗渡 PaneFerry";
        descriptor.vendorID = 0x5046;
        descriptor.productID = 1;
        descriptor.serialNum = 1;
        descriptor.queue = dispatch_get_main_queue();
        descriptor.maxPixelsWide = width;
        descriptor.maxPixelsHigh = height;
        descriptor.sizeInMillimeters = CGSizeMake(width * 0.2646, height * 0.2646);
        id mode = [(id<PFDisplayMode>)[NSClassFromString(@"CGVirtualDisplayMode") alloc]
                   initWithWidth:width height:height refreshRate:refreshRate];
        if (!mode) return nil;
        id<PFSettings> settings = [NSClassFromString(@"CGVirtualDisplaySettings") new];
        settings.modes = @[mode];
        _display = [(id<PFDisplay>)[NSClassFromString(@"CGVirtualDisplay") alloc] initWithDescriptor:descriptor];
        if (![_display applySettings:settings] || ![_display displayID]) return nil;
        _configuredRefreshRate = refreshRate;
    } @catch (NSException *exception) {
        return nil;
    }
    return self;
}
- (CGDirectDisplayID)displayID { return [_display displayID]; }
@end
