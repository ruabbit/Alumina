/* Add a non-destructive rotation gesture to the stock full-screen photo viewer. */
#include "imports.h"
#include <stdint.h>
#define FN(n,t,...) ((t (*)(__VA_ARGS__))(uintptr_t)ADDR_##n)
typedef void *Ref;
static Ref selector(const char *s) { return FN(sel_registerName,Ref,const char *)(s); }
static Ref send(Ref object, const char *s) { return FN(objc_msgSend,Ref,Ref,Ref)(object,selector(s)); }
static Ref string(const char *s) { return FN(CFStringCreateWithCString,Ref,Ref,const char *,unsigned)(0,s,0x08000100); }
static signed char simultaneous(Ref self, Ref cmd, Ref gesture, Ref other) {
    (void)self; (void)cmd; (void)gesture; (void)other; return 1;
}
static const char start_angle[]="dev.armv7.photo.startAngle";
static void rotate(Ref gesture, Ref cmd, Ref sender) {
    (void)cmd; (void)sender;
    Ref scroll=send(gesture,"view");
    Ref tile=send(scroll,"delegate");
    if (!FN(objc_msgSend,signed char,Ref,Ref,Ref)(tile,selector("respondsToSelector:"),selector("imageView"))) return;
    // UIScrollView owns its zoom transform. Rotate its content separately so
    // the final zoom layout cannot undo the viewing angle on release.
    Ref layer=send(scroll,"layer");
    if (!layer) return;
    int state=FN(objc_msgSend,int,Ref,Ref)(gesture,selector("state"));
    Ref key=string("sublayerTransform.rotation.z");
    if (state==1) {
        Ref previous=FN(objc_msgSend,Ref,Ref,Ref,Ref)(layer,selector("valueForKeyPath:"),key);
        FN(objc_setAssociatedObject,void,Ref,const void *,Ref,unsigned)(gesture,start_angle,previous,1);
    }
    Ref initial=FN(objc_getAssociatedObject,Ref,Ref,const void *)(gesture,start_angle);
    float angle=FN(objc_msgSend,float,Ref,Ref)(initial,selector("floatValue"));
    if (state!=4) angle+=FN(objc_msgSend,float,Ref,Ref)(gesture,selector("rotation"));
    Ref number=FN(CFNumberCreate,Ref,Ref,int,const void *)(0,5,&angle);
    Ref transaction=FN(objc_getClass,Ref,const char *)("CATransaction");
    send(transaction,"begin");
    FN(objc_msgSend,void,Ref,Ref,signed char)(transaction,selector("setDisableActions:"),1);
    FN(objc_msgSend,void,Ref,Ref,Ref,Ref)(layer,selector("setValue:forKeyPath:"),number,key);
    send(transaction,"commit");
    FN(CFRelease,void,Ref)(number); FN(CFRelease,void,Ref)(key);
}
extern void original_photo_load(Ref,Ref);
void photo_load(Ref tile,Ref cmd) {
    original_photo_load(tile,cmd);
    Ref scroll=send(tile,"scrollView");
    if (!scroll) return;
    const char *name="ARMv7PhotoRotationRecognizer";
    Ref cls=FN(objc_getClass,Ref,const char *)(name);
    Ref action=selector("armv7Rotate:");
    if (!cls) {
        Ref base=FN(objc_getClass,Ref,const char *)("UIRotationGestureRecognizer");
        cls=FN(objc_allocateClassPair,Ref,Ref,const char *,unsigned)(base,name,0);
        if (!cls) return;
        FN(class_addMethod,signed char,Ref,Ref,void *,const char *)(cls,action,(void *)rotate,"v@:@");
        FN(class_addMethod,signed char,Ref,Ref,void *,const char *)(cls,selector("gestureRecognizer:shouldRecognizeSimultaneouslyWithGestureRecognizer:"),(void *)simultaneous,"c@:@@");
        FN(objc_registerClassPair,void,Ref)(cls);
    }
    Ref gesture=FN(objc_msgSend,Ref,Ref,Ref,Ref,Ref)(send(cls,"alloc"),selector("initWithTarget:action:"),0,0);
    FN(objc_msgSend,void,Ref,Ref,Ref,Ref)(gesture,selector("addTarget:action:"),gesture,action);
    FN(objc_msgSend,void,Ref,Ref,Ref)(gesture,selector("setDelegate:"),gesture);
    FN(objc_msgSend,void,Ref,Ref,Ref)(scroll,selector("addGestureRecognizer:"),gesture);
    send(gesture,"release");
}
