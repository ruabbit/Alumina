extern id original_constraints(id source, SEL selector);
extern signed char original_refresh(id source, SEL selector);

// The 9A334 getter retains its cached constraints before autoreleasing them.
// Refresh releases the same cache slot before clearing it. Synchronize on the
// source so the getter finishes acquiring ownership before refresh can run.
id synchronized_constraints(id source, SEL selector) {
    @synchronized (source) {
        return original_constraints(source, selector);
    }
}

signed char synchronized_refresh(id source, SEL selector) {
    @synchronized (source) {
        return original_refresh(source, selector);
    }
}
