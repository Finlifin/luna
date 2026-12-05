//! An owned HIR package whose arena is constructed in a generative scope.
//! The package can only borrow that arena or static data. Its references are
//! exposed with the owner's borrow lifetime, never the erased storage lifetime.
use hir::{HirArena, Package};

pub struct HirPackageBox {
    // Drop the package before its allocation owner.
    package: Package<'static>,
    arena: Box<HirArena>,
}

impl HirPackageBox {
    /// Build a package inside its allocation owner's scope.
    ///
    /// The higher-ranked callback prevents a package borrowing an unrelated
    /// arena from being smuggled into the owned result.
    ///
    /// ```compile_fail
    /// fn detach<'hir>(foreign: hir::Package<'hir>) -> middle::HirPackageBox {
    ///     middle::HirPackageBox::new(|_| foreign)
    /// }
    /// ```
    ///
    /// Shared allocation requires a thread-safe arena; moving an unaliased
    /// owner is governed separately by its natural auto traits.
    ///
    /// ```compile_fail
    /// fn share(package: std::sync::Arc<middle::HirPackageBox>) {
    ///     std::thread::spawn(move || drop(package));
    /// }
    /// ```
    pub fn new(build: impl for<'hir> FnOnce(&'hir HirArena) -> Package<'hir>) -> Self {
        let arena = Box::new(HirArena::new());
        let package = build(&arena);
        // SAFETY: the callback must work for any arena borrow lifetime. The
        // returned package can therefore borrow only this arena or static data.
        // The boxed arena stays at its address and outlives the package. The
        // accessor shortens all exposed references to the owner's borrow.
        let package = unsafe { std::mem::transmute::<Package<'_>, Package<'static>>(package) };
        Self { package, arena }
    }

    /// Mutate the owned package in place while allocating any new HIR nodes in
    /// the same arena.
    pub fn with_mut(&mut self, f: impl for<'hir> FnOnce(&mut Package<'hir>, &'hir HirArena)) {
        // SAFETY: `self.arena` is pinned on the heap inside `Box` for the
        // entire lifetime of `self` and drops after `self.package`. Because `f`
        // is higher-ranked over `'hir` and returns `()`, it cannot smuggle
        // shorter-lived borrows into `self.package` or leak `'hir` references.
        let arena_ptr: *const HirArena = &*self.arena;
        let pkg_ptr: *mut Package<'static> = &mut self.package;
        f(unsafe { &mut *pkg_ptr }, unsafe { &*arena_ptr });
    }

    pub fn package(&self) -> &Package<'_> {
        &self.package
    }

    pub fn arena(&self) -> &HirArena {
        &self.arena
    }
}

// SAFETY: `HirPackageBox` uniquely owns both its `HirArena` allocation and the
// `Package` borrowing only from that arena (or `'static`). Moving exclusive
// ownership across threads does not share the arena concurrently; `HirPackageBox`
// remains `!Sync` so `Arc<HirPackageBox>` cannot be sent across threads.
unsafe impl Send for HirPackageBox {}
