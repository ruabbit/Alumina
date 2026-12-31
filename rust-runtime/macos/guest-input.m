#import <AppKit/AppKit.h>
#import <math.h>

// Called on the main thread, with guest coordinates in points.
extern void armv7_input_packet(uint32_t kind, uint32_t a, uint32_t b, uint32_t c, uint32_t d);
static uint32_t bits(float f) { union { float f; uint32_t u; } n = { .f=f }; return n.u; }
static void contact(unsigned kind, NSPoint a, NSPoint b) {
    armv7_input_packet(kind,bits(a.x),bits(a.y),bits(b.x),bits(b.y));
}
static CGFloat bound(CGFloat x, CGFloat max) { return fmin(max,fmax(0,x)); }
// Contacts stay one point inside the right and bottom edges.
static NSPoint guestPoint(NSPoint local, NSRect view, NSSize guest) {
    return NSMakePoint(bound((local.x-NSMinX(view))*guest.width/view.size.width,guest.width-1),
                       bound((local.y-NSMinY(view))*guest.height/view.size.height,guest.height-1));
}
// Apple virtual key positions to USB HID Keyboard/Keypad usages.
static unsigned usage(NSEvent *e) {
    static const uint8_t codes[128] = {
        [0]=4,[1]=22,[2]=7,[3]=9,[4]=11,[5]=10,[6]=29,[7]=27,[8]=6,[9]=25,
        [11]=5,[12]=20,[13]=26,[14]=8,[15]=21,[16]=28,[17]=23,[18]=30,[19]=31,
        [20]=32,[21]=33,[22]=35,[23]=34,[24]=46,[25]=38,[26]=36,[27]=45,[28]=37,
        [29]=39,[30]=48,[31]=18,[32]=24,[33]=47,[34]=12,[35]=19,[36]=40,[37]=15,
        [38]=13,[39]=52,[40]=14,[41]=51,[42]=49,[43]=54,[44]=56,[45]=17,[46]=16,
        [47]=55,[48]=43,[49]=44,[50]=53,[51]=42,[53]=41,[76]=88,[115]=74,[116]=75,
        [117]=76,[119]=77,[121]=78,[123]=80,[124]=79,[125]=81,[126]=82
    };
    return e && e.keyCode<128 ? codes[e.keyCode] : 0;
}
static uint32_t scalar(NSString *text, NSUInteger *index) {
    if (*index>=text.length) return 0;
    uint32_t c=[text characterAtIndex:(*index)++];
    if (CFStringIsSurrogateHighCharacter(c) && *index<text.length) {
        unichar low=[text characterAtIndex:*index];
        if (CFStringIsSurrogateLowCharacter(low)) { c|=(uint32_t)low<<16; ++*index; }
    }
    return c;
}
@interface GuestTextView : NSTextView
@property(nonatomic,weak) NSView *host;
@property NSRect guestRect, hitRect;
@property NSSize guestSize;
@property BOOL active, guestFocus, scrolling, transforming;
@property BOOL magnifying, rotating;
@property BOOL clearingComposition;
@property NSPoint anchor, finger;
@property NSPoint wheelOrigin, wheelDelta;
@property BOOL wheelPending, wheelHasPhase;
@property int wheelAxis; // 0 = free 2D, 1 = horizontal lock, 2 = vertical lock
@property CGFloat radius, angle;
@property NSTimeInterval lastWheel;
@property(nonatomic,strong) NSEvent *key;
@property(nonatomic,strong) NSMutableDictionary<NSNumber *, NSArray *> *down;
@end
@implementation GuestTextView
- (CGFloat)maxX { return self.guestSize.width-1; }
- (CGFloat)maxY { return self.guestSize.height-1; }
- (NSView *)hitTest:(NSPoint)p { return nil; }
- (void)emit:(NSString *)text physical:(BOOL)physical {
    NSEvent *e=self.key;
    NSUInteger i=0, j=0;
    while (i<text.length) {
        uint32_t ch=scalar(text,&i), plain=physical ? scalar(e.charactersIgnoringModifiers,&j) : ch;
        BOOL keep=physical && i==text.length;
        uint32_t flags=physical ? e.modifierFlags & 0x1f0000 : 0, code=physical ? usage(e) : 0;
        if (physical) {
            // GraphicsServices uses character codes 28–31 for cursor movement.
            switch (code) {
                case 80: ch=plain=28; break;
                case 79: ch=plain=29; break;
                case 82: ch=plain=30; break;
                case 81: ch=plain=31; break;
                case 42: ch=plain=8; break;
            }
        }
        armv7_input_packet(11,flags,code,ch,plain);
        if (keep) self.down[@(e.keyCode)]=@[@(flags),@(code),@(ch),@(plain)];
        else armv7_input_packet(12,flags,code,ch,plain);
    }
}
- (void)insertText:(id)string replacementRange:(NSRange)range {
    if (self.clearingComposition) {
        [super insertText:string replacementRange:range];
        return;
    }
    NSString *text=[string isKindOfClass:NSAttributedString.class] ? [string string] : string;
    BOOL physical=self.key && !self.hasMarkedText && [text isEqual:self.key.characters];
    [self clearComposition:NO];
    [self emit:text physical:physical];
}
- (void)clearComposition:(BOOL)discard {
    self.clearingComposition=YES;
    if (self.hasMarkedText) {
        if (discard) [self.inputContext discardMarkedText];
        [self unmarkText];
    }
    self.string=@"";
    self.clearingComposition=NO;
}
- (void)doCommandBySelector:(SEL)selector {
    if (self.hasMarkedText || !self.key) { [super doCommandBySelector:selector]; return; }
    [self emit:self.key.characters physical:YES];
}
- (void)releaseKey:(NSNumber *)key {
    NSArray *a=self.down[key];
    if (a) { armv7_input_packet(12,[a[0] unsignedIntValue],[a[1] unsignedIntValue],[a[2] unsignedIntValue],[a[3] unsignedIntValue]); [self.down removeObjectForKey:key]; }
}
- (void)finishGesture {
    if (self.scrolling) contact(3,self.finger,NSZeroPoint);
    if (self.transforming) [self transformPacket:10];
    self.scrolling=NO; self.transforming=NO; self.magnifying=NO; self.rotating=NO;
    self.wheelPending=NO; self.wheelDelta=NSZeroPoint; self.wheelHasPhase=NO; self.wheelAxis=0;
}
- (void)clearFocus {
    [self finishGesture];
    for (NSNumber *key in self.down.allKeys) [self releaseKey:key];
    if (self.hasMarkedText) [self clearComposition:YES];
    if (self.window.firstResponder==self) [self.window makeFirstResponder:self.host];
    self.guestFocus=NO;
}
- (void)transformPacket:(unsigned)kind {
    CGFloat dx=self.radius*cos(self.angle), dy=self.radius*sin(self.angle);
    NSPoint a=NSMakePoint(bound(self.anchor.x-dx,self.maxX),bound(self.anchor.y-dy,self.maxY));
    NSPoint b=NSMakePoint(bound(self.anchor.x+dx,self.maxX),bound(self.anchor.y+dy,self.maxY));
    contact(kind,a,b);
}
static double scaleWheelDelta(double delta, BOOL precise, double guestW, double rectW) {
    if (delta == 0.0 || rectW <= 0.0 || guestW <= 0.0) return 0.0;
    double gain = (precise ? 1.0 : 32.0) * guestW / rectW;
    double scaled = delta * gain;
    if (precise) {
        // Damp small trackpad micro-swipes to avoid oversensitive jumps while
        // preserving 1:1 tracking for sustained continuous scrolling.
        double mag = fabs(scaled);
        double factor = mag < 4.0 ? 0.50
                      : (mag < 20.0 ? (0.50 + 0.50 * ((mag - 4.0) / 16.0)) : 1.0);
        scaled *= factor;
    }
    return scaled;
}
- (void)processWheel:(NSEvent *)e at:(NSPoint)p {
    if (e.momentumPhase!=NSEventPhaseNone) return; // UIKit computes the flick after lift.
    CGFloat dx=scaleWheelDelta(e.scrollingDeltaX, e.hasPreciseScrollingDeltas, self.guestSize.width, self.guestRect.size.width);
    CGFloat dy=scaleWheelDelta(e.scrollingDeltaY, e.hasPreciseScrollingDeltas, self.guestSize.width, self.guestRect.size.width);
    if (self.transforming) { self.anchor=NSMakePoint(bound(self.anchor.x+dx,self.maxX),bound(self.anchor.y+dy,self.maxY)); [self transformPacket:9]; return; }
    if (e.phase & NSEventPhaseCancelled) { [self finishGesture]; return; }
    if (e.phase & NSEventPhaseBegan) [self finishGesture];
    if (e.phase != NSEventPhaseNone) self.wheelHasPhase=YES;
    if (dx!=0 || dy!=0) {
        self.lastWheel=NSProcessInfo.processInfo.systemUptime;
        if (self.scrolling) {
            if (self.wheelAxis==1) dy=0;
            else if (self.wheelAxis==2) dx=0;
        }
        NSPoint next=NSMakePoint(bound(self.finger.x+dx,self.maxX),bound(self.finger.y+dy,self.maxY));
        if (self.scrolling && NSEqualPoints(next,self.finger)) {
            if (self.wheelAxis==1) {
                // Horizontal paging swipes stay clamped at the edge rather than
                // lifting and starting a spurious second touch mid-swipe (which
                // can land on Spotlight's newly raised keyboard).
                if (e.phase & (NSEventPhaseCancelled|NSEventPhaseEnded)) [self finishGesture];
                return;
            }
            contact(3,self.finger,NSZeroPoint);
            self.scrolling=NO; self.wheelPending=YES;
            self.wheelOrigin=NSMakePoint(self.guestSize.width/2,self.guestSize.height*0.4);
        }
        if (!self.scrolling) {
            if (!self.wheelPending) { self.wheelOrigin=p; self.wheelPending=YES; self.wheelAxis=0; }
            self.wheelDelta=NSMakePoint(self.wheelDelta.x+dx,self.wheelDelta.y+dy);
            dx=self.wheelDelta.x; dy=self.wheelDelta.y;
            // A wheel gesture has no tap meaning. Start a contact only once
            // we can deliver a drag, even if the pointer is against an edge.
            const CGFloat startDistance=16;
            CGFloat distance=fmax(fabs(dx),fabs(dy));
            if (distance>=startDistance) {
                if (fabs(dx)>=fabs(dy)*2.) { self.wheelAxis=1; dy=0; }
                else if (fabs(dy)>=fabs(dx)*2.) { self.wheelAxis=2; dx=0; }
                else { self.wheelAxis=0; }
                distance=fmax(fabs(dx),fabs(dy));
                CGFloat sx=startDistance*dx/distance, sy=startDistance*dy/distance;
                NSPoint origin=self.wheelOrigin;
                if (self.wheelAxis==1 && self.guestSize.height>=480) {
                    // Keep horizontal trackpad swipes above the portrait keyboard
                    // band (216 pt) so paging out of Spotlight never hits keys.
                    CGFloat safeY=self.guestSize.height-230;
                    if (origin.y>safeY) origin.y=safeY;
                }
                origin.x=bound(origin.x+sx,self.maxX)-sx;
                origin.y=bound(origin.y+sy,self.maxY)-sy;
                contact(1,origin,NSZeroPoint);
                next=NSMakePoint(bound(origin.x+dx,self.maxX),bound(origin.y+dy,self.maxY));
                self.scrolling=YES; self.wheelPending=NO; self.wheelDelta=NSZeroPoint;
            }
        }
        if (self.scrolling) { self.finger=next; contact(2,next,NSZeroPoint); }
    }
    if (e.phase & (NSEventPhaseCancelled|NSEventPhaseEnded)) [self finishGesture];
}
- (NSEvent *)route:(NSEvent *)e {
    if (!self.active || (e.window!=self.host.window && !(e.window==nil && self.host.window.isKeyWindow))) return e;
    if (getenv("ARMV7_TRACE_UI_INPUT") && (e.type==NSEventTypeKeyDown || e.type==NSEventTypeLeftMouseDown)) fprintf(stderr,"guest-host-event %lu focus=%d\n",(unsigned long)e.type,self.guestFocus);
    NSPoint local=[self.host convertPoint:e.locationInWindow fromView:nil];
    if (!self.host.isFlipped) local.y=NSMaxY(self.host.bounds)-local.y;
    BOOL inside=NSPointInRect(local,self.hitRect);
    NSPoint p=guestPoint(local,self.guestRect,self.guestSize);
    if (e.type==NSEventTypeLeftMouseDown) {
        if (inside) { [self finishGesture]; self.guestFocus=YES; [self.window makeFirstResponder:self]; }
        else [self clearFocus];
        return e;
    }
    if (e.type==NSEventTypeKeyUp && self.down[@(e.keyCode)]) { [self releaseKey:@(e.keyCode)]; return nil; }
    if (e.type==NSEventTypeKeyDown && self.guestFocus) {
        // Keep native application and window shortcuts with AppKit.
        if ((e.modifierFlags & NSEventModifierFlagCommand) && [@[@"q",@"w",@"h",@"m",@"`",@"\t"] containsObject:e.charactersIgnoringModifiers.lowercaseString]) return e;
        if (e.modifierFlags & NSEventModifierFlagCommand && [e.charactersIgnoringModifiers.lowercaseString isEqualToString:@"v"]) {
            NSString *paste=[NSPasteboard.generalPasteboard stringForType:NSPasteboardTypeString];
            if (paste) [self emit:paste physical:NO];
            return nil;
        }
        self.key=e;
        if (e.modifierFlags & (NSEventModifierFlagCommand|NSEventModifierFlagControl)) [self emit:e.charactersIgnoringModifiers physical:YES];
        else [self interpretKeyEvents:@[e]];
        self.key=nil; return nil;
    }
    if (!(inside || self.transforming || self.scrolling || self.wheelPending)) return e;
    if (e.type==NSEventTypeScrollWheel) { [self processWheel:e at:p]; return nil; }
    if (e.type==NSEventTypeMagnify || e.type==NSEventTypeRotate) {
        BOOL ending=(e.phase & (NSEventPhaseEnded|NSEventPhaseCancelled))!=0;
        if (ending && !self.transforming) return nil;
        if (!self.transforming) { [self finishGesture]; self.anchor=p; self.radius=35; self.angle=0; self.transforming=YES; [self transformPacket:8]; }
        if (e.type==NSEventTypeMagnify) {
            self.magnifying=!ending;
            self.radius=fmax(2,fmin(240,self.radius*(1+e.magnification)));
        } else {
            self.rotating=!ending;
            self.angle-=e.rotation*M_PI/180.;
        }
        [self transformPacket:9];
        if (ending && !self.magnifying && !self.rotating) [self finishGesture];
        return nil;
    }
    if (e.type==NSEventTypeEndGesture && self.transforming) { [self finishGesture]; return nil; }
    return e;
}
@end

void armv7_input_view(NSView *host, float x, float y, float w, float h, float guestW, float guestH, float left, float top, float right, float bottom, bool active) {
    static GuestTextView *editor;
    if (!editor) {
        editor=[[GuestTextView alloc] initWithFrame:NSMakeRect(0,0,1,1)]; editor.host=host; editor.down=[NSMutableDictionary dictionary]; editor.alphaValue=0; editor.richText=NO;
        [host addSubview:editor];
        NSEventMask mask=NSEventMaskLeftMouseDown|NSEventMaskKeyDown|NSEventMaskKeyUp|NSEventMaskScrollWheel|NSEventMaskMagnify|NSEventMaskRotate|NSEventMaskEndGesture;
        [NSEvent addLocalMonitorForEventsMatchingMask:mask handler:^NSEvent *(NSEvent *e){ return [editor route:e]; }];
        [NSNotificationCenter.defaultCenter addObserverForName:NSWindowDidResignKeyNotification object:host.window queue:nil usingBlock:^(NSNotification *n){ [editor clearFocus]; }];
    }
    if (editor.active && !active) [editor clearFocus];
    editor.active=active; editor.guestRect=NSMakeRect(x,y,w,h); editor.guestSize=NSMakeSize(guestW,guestH); editor.hitRect=NSMakeRect(left,top,right-left,bottom-top);
    if (!editor.wheelHasPhase && (editor.scrolling || editor.wheelPending) &&
        NSProcessInfo.processInfo.systemUptime-editor.lastWheel>0.16) [editor finishGesture];
}

void armv7_guest_point(double x, double y, double left, double top, double w, double h, double guestW, double guestH, double *out) {
    NSPoint p=guestPoint(NSMakePoint(x,y),NSMakeRect(left,top,w,h),NSMakeSize(guestW,guestH));
    out[0]=p.x; out[1]=p.y;
}

double armv7_scale_wheel_delta(double delta, bool precise, double guestW, double rectW) {
    return scaleWheelDelta(delta, precise ? YES : NO, guestW, rectW);
}

// Pure wheel state transition helper used by unit tests to verify axis locking,
// keyboard-safe horizontal swipe origin, and edge clamping without AppKit events.
int armv7_test_horizontal_swipe(double guestW, double guestH, double startX, double startY,
                                const double *dxs, const double *dys, int count,
                                uint32_t *outKinds, double *outXs, double *outYs, int cap) {
    int n = 0;
    BOOL scrolling = NO, pending = NO;
    int axis = 0;
    NSPoint origin = NSZeroPoint, delta = NSZeroPoint, finger = NSZeroPoint;
    CGFloat maxX = guestW - 1, maxY = guestH - 1;
    for (int i = 0; i < count; i++) {
        CGFloat dx = dxs[i], dy = dys[i];
        if (dx == 0 && dy == 0) continue;
        if (scrolling) {
            if (axis == 1) dy = 0;
            else if (axis == 2) dx = 0;
        }
        NSPoint next = NSMakePoint(bound(finger.x + dx, maxX), bound(finger.y + dy, maxY));
        if (scrolling && NSEqualPoints(next, finger)) {
            if (axis == 1) continue;
            if (n < cap) { outKinds[n] = 3; outXs[n] = finger.x; outYs[n] = finger.y; n++; }
            scrolling = NO; pending = YES;
            origin = NSMakePoint(guestW / 2, guestH * 0.4);
        }
        if (!scrolling) {
            if (!pending) { origin = NSMakePoint(startX, startY); pending = YES; axis = 0; }
            delta = NSMakePoint(delta.x + dx, delta.y + dy);
            dx = delta.x; dy = delta.y;
            const CGFloat startDistance = 16;
            CGFloat distance = fmax(fabs(dx), fabs(dy));
            if (distance >= startDistance) {
                if (fabs(dx) >= fabs(dy) * 2.) { axis = 1; dy = 0; }
                else if (fabs(dy) >= fabs(dx) * 2.) { axis = 2; dx = 0; }
                else { axis = 0; }
                distance = fmax(fabs(dx), fabs(dy));
                CGFloat sx = startDistance * dx / distance, sy = startDistance * dy / distance;
                NSPoint o = origin;
                if (axis == 1 && guestH >= 480) {
                    CGFloat safeY = guestH - 230;
                    if (o.y > safeY) o.y = safeY;
                }
                o.x = bound(o.x + sx, maxX) - sx;
                o.y = bound(o.y + sy, maxY) - sy;
                if (n < cap) { outKinds[n] = 1; outXs[n] = o.x; outYs[n] = o.y; n++; }
                next = NSMakePoint(bound(o.x + dx, maxX), bound(o.y + dy, maxY));
                scrolling = YES; pending = NO; delta = NSZeroPoint;
            }
        }
        if (scrolling) {
            finger = next;
            if (n < cap) { outKinds[n] = 2; outXs[n] = next.x; outYs[n] = next.y; n++; }
        }
    }
    if (scrolling && n < cap) { outKinds[n] = 3; outXs[n] = finger.x; outYs[n] = finger.y; n++; }
    return n;
}

void armv7_wake_event_loop(void) {
    @autoreleasepool {
        if (!NSApp) return;
        NSEvent *ev = [NSEvent otherEventWithType:NSEventTypeApplicationDefined
                                         location:NSZeroPoint
                                    modifierFlags:0
                                        timestamp:0
                                     windowNumber:0
                                          context:nil
                                          subtype:0
                                            data1:0
                                            data2:0];
        if (ev) [NSApp postEvent:ev atStart:NO];
    }
}
