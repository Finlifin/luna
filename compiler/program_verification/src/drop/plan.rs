//! Acquire destructor choices, then plan against ownership and variant evidence.
//! Steps require normal completion of prior steps; this is not cleanup execution.
use super::*;
use crate::{
    moves::{VARIANT_PATH, VariantSelection},
    ownership::{Availability, CleanupTree, Place, Shape, State},
};
use std::collections::{BTreeMap, BTreeSet};

mod reads;

pub use reads::{CleanupReadFootprint, CleanupReader};

#[derive(Clone, Debug)]
enum Layout<T> {
    Atomic,
    Fields(Vec<T>),
    Variants(Vec<Vec<T>>),
}

#[derive(Clone, Debug)]
pub struct AcquiredCleanup {
    ty: Term,
    resolution: Resolution,
    layout: Layout<AcquiredCleanup>,
    assumptions: Vec<TraitRequirement>,
}

impl AcquiredCleanup {
    pub fn ty(&self) -> &Term {
        &self.ty
    }

    /// Visit every represented component, requiring no custom destructor.
    /// Callers can additionally require Copy capability for each component.
    /// A pointer is atomic: ownership of its target is not implied.
    pub(crate) fn check_trivial_components(
        &self,
        fuel: &mut usize,
        check: &mut impl FnMut(&Term, &mut usize) -> Result<(), String>,
    ) -> Result<(), String> {
        self.visit_components(fuel, &mut |ty, resolution, fuel| {
            if !matches!(resolution, Resolution::NoCustomDrop(_)) {
                return Err(
                    "custom or unresolved Drop responsibility prevents trivial cleanup".into(),
                );
            }
            check(ty, fuel)
        })
    }

    /// Inspect only responsibilities retained by a checked ownership tree.
    /// This is behavior evidence, not permission to execute cleanup or access
    /// storage. Unrefined values still inspect every possible component.
    pub fn visit_remaining_components(
        &self,
        tree: &CleanupTree,
        variants: &[VariantSelection],
        fuel: &mut usize,
        check: &mut impl FnMut(&Term, &Resolution, &mut usize) -> Result<(), String>,
    ) -> Result<(), String> {
        fn visit(
            binding: &AcquiredCleanup,
            tree: &CleanupTree,
            base: &Place,
            variants: &[VariantSelection],
            fuel: &mut usize,
            depth: usize,
            check: &mut impl FnMut(&Term, &Resolution, &mut usize) -> Result<(), String>,
        ) -> Result<(), String> {
            step(fuel, depth)?;
            let Some(children) = &tree.children else {
                return if tree.availability == Availability::Empty {
                    Ok(())
                } else {
                    binding.visit_components(fuel, check)
                };
            };
            if tree.availability != Availability::Empty {
                check(&binding.ty, &binding.resolution, fuel)?;
            }
            if matches!(binding.layout, Layout::Atomic) {
                return Err("residual cleanup shape disagrees with atomic layout".into());
            }
            // An empty list is evidence that every payload field has moved;
            // the enclosing destructor (if any) was still checked above.
            if children.is_empty() {
                return Ok(());
            }
            let fields = match &binding.layout {
                Layout::Fields(fields) => fields,
                Layout::Variants(layouts) => {
                    let relative = tree
                        .place
                        .fields
                        .strip_prefix(base.fields.as_slice())
                        .ok_or("residual cleanup lies outside receiver")?;
                    let mut selected = None;
                    for variant in variants {
                        *fuel = fuel
                            .checked_sub(variant.fields.len() + 1)
                            .ok_or("residual cleanup variant budget exhausted")?;
                        if variant.fields == relative {
                            if selected.replace(variant.index).is_some() {
                                return Err("duplicate residual variant premise".into());
                            }
                        }
                    }
                    layouts
                        .get(selected.ok_or("decomposed cleanup requires a variant premise")?)
                        .ok_or("residual variant out of bounds")?
                }
                Layout::Atomic => unreachable!(),
            };
            for child in children {
                *fuel = fuel
                    .checked_sub(child.place.fields.len() + 1)
                    .ok_or("residual cleanup path budget exhausted")?;
                let index = *child
                    .place
                    .fields
                    .last()
                    .ok_or("residual child has no field")?;
                if child.place.root != tree.place.root
                    || child.place.fields.len() != tree.place.fields.len() + 1
                    || !child.place.fields.starts_with(&tree.place.fields)
                {
                    return Err("residual child is outside parent".into());
                }
                let field = fields
                    .get(index)
                    .ok_or("residual field exceeds acquired layout")?;
                visit(field, child, base, variants, fuel, depth + 1, check)?;
            }
            Ok(())
        }
        visit(self, tree, &tree.place, variants, fuel, 0, check)
    }

    /// Inspect the frozen selection for every possible cleanup component.
    /// This does not authorize memory access or acquire runtime environments.
    pub fn visit_components(
        &self,
        fuel: &mut usize,
        check: &mut impl FnMut(&Term, &Resolution, &mut usize) -> Result<(), String>,
    ) -> Result<(), String> {
        step(fuel, 0)?;
        check(&self.ty, &self.resolution, fuel)?;
        match &self.layout {
            Layout::Atomic => {}
            Layout::Fields(fields) => {
                for field in fields {
                    field.visit_components(fuel, check)?;
                }
            }
            Layout::Variants(variants) => {
                for fields in variants {
                    step(fuel, 0)?;
                    for field in fields {
                        field.visit_components(fuel, check)?;
                    }
                }
            }
        }
        Ok(())
    }
}

impl fmt::Display for AcquiredCleanup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(acquired-cleanup (type {}) {}",
            self.ty, self.resolution
        )?;
        match &self.layout {
            Layout::Atomic => f.write_str(" (atomic)")?,
            Layout::Fields(fields) => {
                f.write_str(" (fields")?;
                for field in fields {
                    write!(f, " {field}")?;
                }
                f.write_str(")")?;
            }
            Layout::Variants(variants) => {
                f.write_str(" (variants")?;
                for (index, fields) in variants.iter().enumerate() {
                    write!(f, " (variant (index {index}) (fields")?;
                    for field in fields {
                        write!(f, " {field}")?;
                    }
                    f.write_str("))")?;
                }
                f.write_str(")")?;
            }
        }
        f.write_str(" (assumptions")?;
        for assumption in &self.assumptions {
            write!(f, " {assumption}")?;
        }
        f.write_str("))")
    }
}

#[derive(Clone, Debug)]
pub struct VariantCleanup {
    pub index: usize,
    pub steps: Vec<CleanupStep>,
}

impl fmt::Display for VariantCleanup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(variant-cleanup (index {}) (steps", self.index)?;
        for step in &self.steps {
            write!(f, " {step}")?;
        }
        f.write_str("))")
    }
}

#[derive(Clone, Debug)]
pub enum CleanupStep {
    /// Mutually exclusive residual layouts, each verified with its own exact
    /// variant premises. Select before running any user destructor.
    SelectVariantPlan { plans: Vec<CleanupPlan> },
    /// Test this position's construction responsibility, not its value bits or
    /// whether every child is present. Children carry independent guards.
    IfConstructed {
        place: Place,
        steps: Vec<CleanupStep>,
    },
    Invoke {
        selected: SelectedDrop,
        access: AccessCheck,
        env_arguments: Vec<nir::program::Expr>,
    },
    /// Execute exactly one branch selected by the actual value's variant tag.
    SwitchVariant {
        place: Place,
        branches: Vec<VariantCleanup>,
    },
    /// Complete ownership responsibility; this does not free backing allocation.
    Release { place: Place, ty: Term },
    /// Dynamically invoke Drop (if owned) and free heap allocation on a trait object.
    DropTraitObject {
        place: Place,
        interface: DeclarationId,
        interface_arguments: Vec<Term>,
        env_count: usize,
    },
}

impl fmt::Display for CleanupStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SelectVariantPlan { plans } => {
                f.write_str("(select-variant-plan")?;
                for plan in plans {
                    write!(f, " {plan}")?;
                }
                f.write_str(")")
            }
            Self::IfConstructed { place, steps } => {
                write!(f, "(if-constructed {place} (steps")?;
                for step in steps {
                    write!(f, " {step}")?;
                }
                f.write_str("))")
            }
            Self::Invoke {
                selected,
                access,
                env_arguments,
            } => {
                write!(f, "(invoke-drop {selected} {access}")?;
                if !env_arguments.is_empty() {
                    f.write_str(" (env")?;
                    for arg in env_arguments {
                        write!(f, " {arg}")?;
                    }
                    f.write_str(")")?;
                }
                f.write_str(")")
            }
            Self::Release { place, ty } => write!(f, "(release-position {place} (type {ty}))"),
            Self::DropTraitObject {
                place,
                interface,
                interface_arguments,
                env_count,
            } => {
                write!(
                    f,
                    "(drop-trait-object {place} (interface {interface} (arguments"
                )?;
                for arg in interface_arguments {
                    write!(f, " {arg}")?;
                }
                write!(f, ")) (env-count {env_count}))")
            }
            Self::SwitchVariant { place, branches } => {
                write!(f, "(switch-variant {place} (branches")?;
                for branch in branches {
                    write!(f, " {branch}")?;
                }
                f.write_str("))")
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct CleanupPlan {
    pub receiver: Place,
    pub initial: Option<CleanupTree>,
    pub variants: Vec<VariantSelection>,
    pub steps: Vec<CleanupStep>,
}

impl fmt::Display for CleanupPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(cleanup-plan (receiver {}) (initial", self.receiver)?;
        if let Some(tree) = &self.initial {
            write!(f, " {tree}")?;
        }
        f.write_str(") (variants")?;
        for variant in &self.variants {
            write!(f, " {variant}")?;
        }
        f.write_str(") (steps")?;
        for step in &self.steps {
            write!(f, " {step}")?;
        }
        f.write_str("))")
    }
}

fn step(fuel: &mut usize, depth: usize) -> Result<(), String> {
    if depth > 128 {
        return Err("cleanup layout depth exhausted".into());
    }
    *fuel = fuel
        .checked_sub(1)
        .ok_or("cleanup planning budget exhausted")?;
    Ok(())
}

fn layout(package: &Package, ty: &Term, fuel: &mut usize) -> Result<Layout<Term>, String> {
    layout_in(package, None, ty, fuel)
}

fn layout_in(
    package: &Package,
    declarations: Option<&crate::declarations::Metadata<'_>>,
    ty: &Term,
    fuel: &mut usize,
) -> Result<Layout<Term>, String> {
    crate::memory::bound_type(ty, fuel)?;
    if let Some(fields) = nir::normal_forms::tuple_fields(Some(package), ty) {
        return Ok(Layout::Fields(fields.to_vec()));
    }
    if let Some((elem, len)) = nir::normal_forms::array_element_and_len(Some(package), ty) {
        return Ok(Layout::Fields(vec![elem.clone(); len]));
    }
    if nir::normal_forms::storage_inner_type(Some(package), ty).is_some() {
        return Ok(Layout::Atomic);
    }
    match ty {
        // Optional cleanup uses a private absent/present switch. Only the
        // present branch owns a payload, including any nested optional value.
        Term::Optional(payload) => Ok(Layout::Variants(vec![vec![], vec![(**payload).clone()]])),
        // Cleanup switch tags are local representation positions: success first,
        // then the retained error-row order. This is not error type identity.
        Term::ErrorResult { errors, result } => Ok(Layout::Variants(
            std::iter::once(vec![(**result).clone()])
                .chain(errors.iter().map(|ty| vec![ty.clone()]))
                .collect(),
        )),
        Term::Nominal {
            declaration,
            arguments,
        } => {
            let struct_def = match declarations {
                Some(meta) => meta.struct_by_id(*declaration),
                None => package
                    .structs
                    .iter()
                    .find(|s| s.declaration == *declaration),
            };
            if let Some(definition) = struct_def {
                Ok(Layout::Fields(
                    definition
                        .instantiate_stored_fields(arguments, &[], fuel)
                        .map_err(|error| error.to_string())?,
                ))
            } else if let Some(definition) = match declarations {
                Some(meta) => meta.enum_by_id(*declaration),
                None => package.enums.iter().find(|e| e.declaration == *declaration),
            } {
                Ok(Layout::Variants(
                    definition
                        .instantiate_variant_fields(arguments, &[], fuel)
                        .map_err(|error| error.to_string())?,
                ))
            } else if let Some(definition) = match declarations {
                Some(meta) => meta.newtype_by_id(*declaration),
                None => package
                    .newtypes
                    .iter()
                    .find(|n| n.declaration == *declaration),
            } {
                // Private representation responsibility; this does not expose a
                // source field or inherit the representation's Drop impl.
                Ok(Layout::Fields(vec![
                    definition
                        .representation_budgeted(arguments, &[], fuel)
                        .map_err(|e| e.to_string())?,
                ]))
            } else {
                Err("cleanup nominal layout is missing".into())
            }
        }
        Term::Record(fields) => Ok(Layout::Fields(
            fields.iter().map(|(_, ty)| ty.clone()).collect(),
        )),
        Term::Tuple(fields)
        | Term::Closure {
            environment: fields,
            ..
        } => Ok(Layout::Fields(fields.clone())),
        Term::Primitive(_)
        | Term::Pointer(_)
        | Term::TraitObject { .. }
        | Term::Function { .. }
        | Term::UnsafeFunction(_)
        | Term::PureFunction(_)
        | Term::ComptimeFunction(_)
        | Term::NormalFormFunction(..) => Ok(Layout::Atomic),
        _ => Err("cleanup layout is not established; opaque heads are not unfolded".into()),
    }
}

fn map_layout<T, U>(
    layout: Layout<T>,
    mut f: impl FnMut(T) -> Result<U, String>,
) -> Result<Layout<U>, String> {
    Ok(match layout {
        Layout::Atomic => Layout::Atomic,
        Layout::Fields(fields) => {
            Layout::Fields(fields.into_iter().map(&mut f).collect::<Result<_, _>>()?)
        }
        Layout::Variants(variants) => Layout::Variants(
            variants
                .into_iter()
                .map(|fields| fields.into_iter().map(&mut f).collect::<Result<_, _>>())
                .collect::<Result<_, _>>()?,
        ),
    })
}

fn same_layout(actual: &Layout<Term>, bound: &Layout<AcquiredCleanup>) -> bool {
    let fields = |a: &[Term], b: &[AcquiredCleanup]| {
        a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a == &b.ty)
    };
    match (actual, bound) {
        (Layout::Atomic, Layout::Atomic) => true,
        (Layout::Fields(a), Layout::Fields(b)) => fields(a, b),
        (Layout::Variants(a), Layout::Variants(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| fields(a, b))
        }
        _ => false,
    }
}

/// Capture before destruction. Moves retain this artifact along with captured
/// runtime environment evidence when applicable.
pub fn acquire_cleanup(
    package: &Package,
    world: &World<'_>,
    protocol: DeclarationId,
    ty: &Term,
    budget: Budget,
    fuel: &mut usize,
) -> Result<AcquiredCleanup, String> {
    fn acquire(
        package: &Package,
        world: &World<'_>,
        protocol: DeclarationId,
        ty: &Term,
        budget: Budget,
        fuel: &mut usize,
        depth: usize,
    ) -> Result<AcquiredCleanup, String> {
        step(fuel, depth)?;
        stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || {
            crate::memory::bound_type(ty, fuel)?;
            let resolution = select(package, world, protocol, ty, budget)?;
            match &resolution {
                Resolution::Pending(reason) => {
                    return Err(format!("cleanup binding is pending: {reason}"));
                }
                Resolution::Assumed { .. } => {
                    return Err("cleanup binding requires concrete implementation evidence".into());
                }
                Resolution::Selected(s) => {
                    for cap in s.capabilities() {
                        if world
                            .given(cap, budget)
                            .map_err(|e| e.to_string())?
                            .is_some()
                        {
                            return Err(
                                "cleanup binding requires concrete capability evidence".into()
                            );
                        }
                        let instance = nir::program::InterfaceInstance {
                            declaration: cap.interface,
                            arguments: cap.interface_arguments.clone(),
                        };
                        let resolved = world
                            .resolve_instance(&instance, &cap.subject, budget)
                            .map_err(|e| e.to_string())?;
                        let Selection::Selected(implementation) = resolved.types.selection else {
                            return Err(
                                "cleanup binding requires concrete capability evidence".into()
                            );
                        };
                        if !matches!(
                            resolved.qualifications.get(&implementation),
                            Some(Qualification::Proved(_))
                        ) {
                            return Err(
                                "cleanup binding requires concrete capability evidence".into()
                            );
                        }
                    }
                }
                _ => (),
            }
            let layout = map_layout(layout(package, ty, fuel)?, |field| {
                acquire(package, world, protocol, &field, budget, fuel, depth + 1)
            })?;
            Ok(AcquiredCleanup {
                ty: ty.clone(),
                resolution,
                layout,
                assumptions: world.assumptions.to_vec(),
            })
        })
    }
    acquire(package, world, protocol, ty, budget, fuel, 0)
}

#[derive(Clone, Debug, PartialEq)]
pub struct RequiredDropInstance {
    pub declaration: DeclarationId,
    pub arguments: Vec<Term>,
    pub subject: Term,
}

impl fmt::Display for RequiredDropInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(required-drop-instance (declaration {}) (arguments",
            self.declaration
        )?;
        for argument in &self.arguments {
            write!(f, " {argument}")?;
        }
        write!(f, ") (subject {}))", self.subject)
    }
}

pub(super) fn record_missing_runtime_instance(
    missing: &mut Vec<RequiredDropInstance>,
    declaration: DeclarationId,
    arguments: &[Term],
    subject: &Term,
    fuel: &mut usize,
) -> Result<(), String> {
    *fuel = fuel
        .checked_sub(missing.len().saturating_add(1))
        .ok_or("missing destructor instance budget exhausted")?;
    if let Some(existing) = missing
        .iter()
        .find(|item| item.declaration == declaration && item.arguments == arguments)
    {
        if &existing.subject != subject {
            return Err("cleanup method has inconsistent receiver types".into());
        }
        return Ok(());
    }
    for argument in arguments {
        crate::memory::bound_type(argument, fuel)?;
    }
    crate::memory::bound_type(subject, fuel)?;
    missing.push(RequiredDropInstance {
        declaration,
        arguments: arguments.to_vec(),
        subject: subject.clone(),
    });
    Ok(())
}

struct Planner<'a, 'w> {
    package: &'a Package,
    world: &'a World<'w>,
    base: &'a Place,
    variants: &'a [VariantSelection],
    domains: &'a BTreeMap<Vec<usize>, BTreeSet<usize>>,
    qualified_path: Vec<usize>,
    fuel: &'a mut usize,
    pointers: Option<PointerMemory<'a>>,
    retired: Vec<Place>,
    variant_layouts: std::collections::BTreeMap<Place, super::access::VariantLayout>,
    missing_runtime_instances: Option<&'a mut Vec<RequiredDropInstance>>,
    access_context: Option<super::access::AccessContext<'a>>,
}

impl Planner<'_, '_> {
    fn shape(&mut self, binding: &AcquiredCleanup, depth: usize) -> Result<Shape, String> {
        step(self.fuel, depth)?;
        match &binding.layout {
            Layout::Fields(fields) => Ok(Shape::Fields(
                fields
                    .iter()
                    .map(|f| self.shape(f, depth + 1))
                    .collect::<Result<_, _>>()?,
            )),
            _ => Ok(Shape::Value),
        }
    }

    fn children(
        &mut self,
        fields: &[AcquiredCleanup],
        state: &State,
        tree: &CleanupTree,
        depth: usize,
        steps: &mut Vec<CleanupStep>,
    ) -> Result<(), String> {
        if state
            .field_count(&tree.place)
            .map_err(|e| format!("cleanup shape: {e:?}"))?
            != Some(fields.len())
        {
            return Err("cleanup ownership shape disagrees with acquired layout".into());
        }
        let children = tree
            .children
            .as_ref()
            .ok_or("cleanup ownership shape disagrees with acquired layout")?;
        for child in children {
            let index = *child
                .place
                .fields
                .last()
                .ok_or("cleanup child lacks a field position")?;
            let mut expected = tree.place.clone();
            expected.fields.push(index);
            if child.place != expected {
                return Err("cleanup child is outside its parent".into());
            }
            let field = fields
                .get(index)
                .ok_or("cleanup child index exceeds acquired layout")?;
            self.qualified_path.push(index);
            let result = self.visit(field, state, child, depth + 1, steps);
            self.qualified_path.pop();
            result?;
        }
        Ok(())
    }

    fn variant_children(
        &mut self,
        index: usize,
        fields: &[AcquiredCleanup],
        state: &State,
        tree: &CleanupTree,
        depth: usize,
        steps: &mut Vec<CleanupStep>,
    ) -> Result<(), String> {
        let mut layout = vec![];
        for field in fields {
            crate::memory::bound_type(&field.ty, self.fuel)?;
            layout.push(field.ty.clone());
        }
        step(self.fuel, tree.place.fields.len())?;
        let previous = self.variant_layouts.insert(
            tree.place.clone(),
            super::access::VariantLayout {
                index,
                fields: layout,
            },
        );
        self.qualified_path.extend([VARIANT_PATH, index]);
        let result = self.variant_children_with_layout(fields, state, tree, depth, steps);
        self.qualified_path.truncate(self.qualified_path.len() - 2);
        if let Some(previous) = previous {
            self.variant_layouts.insert(tree.place.clone(), previous);
        } else {
            self.variant_layouts.remove(&tree.place);
        }
        result
    }

    fn variant_children_with_layout(
        &mut self,
        fields: &[AcquiredCleanup],
        state: &State,
        tree: &CleanupTree,
        depth: usize,
        steps: &mut Vec<CleanupStep>,
    ) -> Result<(), String> {
        if tree.children.is_some() {
            return self.children(fields, state, tree, depth, steps);
        }
        if tree.availability != Availability::Present {
            return Err("opaque enum payload is not fully present".into());
        }
        let shape = Shape::Fields(
            fields
                .iter()
                .map(|f| self.shape(f, depth + 1))
                .collect::<Result<_, _>>()?,
        );
        let mut refined = state
            .join(state, self.fuel)
            .map_err(|e| format!("variant state: {e:?}"))?;
        refined
            .refine_present_payload(&tree.place, &shape, self.fuel)
            .map_err(|e| format!("variant payload: {e:?}"))?;
        let payload = refined
            .cleanup_tree(&tree.place, self.fuel)
            .map_err(|e| format!("variant cleanup tree: {e:?}"))?
            .ok_or("missing variant payload")?;
        self.children(fields, &refined, &payload, depth, steps)
    }

    fn variant_payload(
        &mut self,
        variants: &[Vec<AcquiredCleanup>],
        state: &State,
        tree: &CleanupTree,
        depth: usize,
        steps: &mut Vec<CleanupStep>,
    ) -> Result<(), String> {
        if variants.is_empty() {
            return Err("enum cleanup has no constructible variant".into());
        }
        let relative = tree
            .place
            .fields
            .strip_prefix(self.base.fields.as_slice())
            .ok_or("variant outside cleanup root")?;
        if let Some(evidence) = self.variants.iter().find(|v| v.fields == relative) {
            let fields = variants
                .get(evidence.index)
                .ok_or("cleanup variant index is out of bounds")?;
            self.variant_children(evidence.index, fields, state, tree, depth, steps)?;
        } else {
            if tree.children.is_some() {
                return Err("decomposed enum cleanup requires active variant evidence".into());
            }
            let mut branches = vec![];
            for (index, fields) in variants.iter().enumerate() {
                step(self.fuel, 0)?;
                if self
                    .domains
                    .get(&self.qualified_path)
                    .or_else(|| self.domains.get(relative))
                    .is_some_and(|tags| !tags.contains(&index))
                {
                    continue;
                }
                let mut branch = vec![];
                let retired_before = self.retired.len();
                self.variant_children(index, fields, state, tree, depth, &mut branch)?;
                self.retired.truncate(retired_before);
                branches.push(VariantCleanup {
                    index,
                    steps: branch,
                });
            }
            steps.push(CleanupStep::SwitchVariant {
                place: tree.place.clone(),
                branches,
            });
        }
        Ok(())
    }

    fn visit(
        &mut self,
        binding: &AcquiredCleanup,
        state: &State,
        tree: &CleanupTree,
        depth: usize,
        steps: &mut Vec<CleanupStep>,
    ) -> Result<(), String> {
        step(self.fuel, depth)?;
        stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || {
            self.visit_inner(binding, state, tree, depth, steps)
        })
    }

    fn visit_inner(
        &mut self,
        binding: &AcquiredCleanup,
        state: &State,
        tree: &CleanupTree,
        depth: usize,
        steps: &mut Vec<CleanupStep>,
    ) -> Result<(), String> {
        if binding.assumptions != self.world.assumptions {
            return Err("cleanup binding assumptions changed".into());
        }
        if !same_layout(
            &layout_in(
                self.package,
                self.access_context.as_ref().map(|ctx| ctx.declarations),
                &binding.ty,
                self.fuel,
            )?,
            &binding.layout,
        ) {
            return Err("acquired cleanup field layout changed".into());
        }
        let evidence = match &binding.resolution {
            Resolution::NoCustomDrop(e) => e,
            Resolution::Selected(s) => &s.evidence,
            _ => return Err("cleanup binding has no concrete resolution".into()),
        };
        if !self
            .world
            .index
            .type_resolution_is_current(evidence.type_selection())
        {
            return Err("cleanup binding belongs to a different implementation world".into());
        }
        evidence.check_world(self.world, self.fuel)?;
        if matches!(binding.layout, Layout::Atomic) && tree.children.is_some() {
            return Err("cleanup ownership shape disagrees with acquired layout".into());
        }
        let conditional = tree.availability == Availability::Conditional;
        if tree.availability != Availability::Empty {
            if let Resolution::Selected(selected) = &binding.resolution {
                if !selected.program.preconditions.is_empty()
                    || !selected.program.postconditions.is_empty()
                    || !selected.contract.program.preconditions.is_empty()
                    || !selected.contract.program.postconditions.is_empty()
                {
                    return Err(
                        "cleanup program specification obligations are not discharged".into(),
                    );
                }
                if let Some(missing) = self.missing_runtime_instances.as_deref_mut()
                    && match self.access_context.as_ref() {
                        Some(ctx) => ctx.declarations.runtime_instance_body_checked_unmetered(
                            selected.method.body,
                            &selected.method.arguments,
                        ),
                        None => self.package.runtime_instance_body_checked(
                            selected.method.body,
                            &selected.method.arguments,
                        ),
                    }
                    .map_err(str::to_owned)?
                    .is_none()
                {
                    record_missing_runtime_instance(
                        missing,
                        selected.method.body,
                        &selected.method.arguments,
                        &selected.subject,
                        self.fuel,
                    )?;
                } else {
                    let guarded;
                    let access_state = if conditional {
                        guarded = state
                            .under_construction_guard(&tree.place, true, self.fuel)
                            .map_err(|e| format!("cleanup construction guard: {e:?}"))?;
                        &guarded
                    } else {
                        state
                    };
                    let access = super::access::check_access_with_context(
                        self.package,
                        self.world,
                        selected,
                        access_state,
                        &tree.place,
                        self.pointers,
                        &self.variant_layouts,
                        self.access_context.as_mut(),
                        self.fuel,
                    )
                    .map_err(|e| {
                        if conditional {
                            format!(
                                "construction guard does not establish destructor field access: {e}"
                            )
                        } else {
                            e
                        }
                    })?;
                    for (access, targets) in access.footprint.accesses.iter().zip(&access.targets) {
                        if access.read_value {
                            for target in targets {
                                super::access::check_retired(&self.retired, target, self.fuel)?;
                            }
                        }
                    }
                    let env_arguments = access.env_arguments.clone();
                    let invoke = CleanupStep::Invoke {
                        selected: selected.clone(),
                        access,
                        env_arguments,
                    };
                    steps.push(if conditional {
                        CleanupStep::IfConstructed {
                            place: tree.place.clone(),
                            steps: vec![invoke],
                        }
                    } else {
                        invoke
                    });
                }
            }
        }
        let dyn_drop_info = match &binding.ty {
            Term::TraitObject {
                interface,
                arguments,
            } => Some((*interface, arguments.clone(), 0usize)),
            Term::Closure {
                environment,
                signature,
            } => {
                if let Term::TraitObject {
                    interface,
                    arguments,
                } = signature.as_ref()
                {
                    Some((*interface, arguments.clone(), environment.len()))
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some((interface, interface_arguments, env_count)) = dyn_drop_info {
            let dyn_drop = CleanupStep::DropTraitObject {
                place: tree.place.clone(),
                interface,
                interface_arguments,
                env_count,
            };
            steps.push(if conditional {
                CleanupStep::IfConstructed {
                    place: tree.place.clone(),
                    steps: vec![dyn_drop],
                }
            } else {
                dyn_drop
            });
        }
        match &binding.layout {
            Layout::Atomic => (),
            Layout::Fields(fields) => self.children(fields, state, tree, depth, steps)?,
            Layout::Variants(variants) => {
                if conditional && tree.children.is_none() {
                    // Opaque variants have one token for the entire payload;
                    // unlike decomposed fields their tag cannot be read until
                    // the token is known live. Refinement below must not invent
                    // evidence for an already decomposed conditional payload.
                    let guarded = state
                        .under_construction_guard(&tree.place, true, self.fuel)
                        .map_err(|e| format!("enum construction guard: {e:?}"))?;
                    let mut present = tree.clone();
                    present.availability = Availability::Present;
                    // Plan only the payload here: the custom destructor has
                    // already been emitted, and release follows below.
                    let mut payload = vec![];
                    self.variant_payload(variants, &guarded, &present, depth, &mut payload)?;
                    steps.push(CleanupStep::IfConstructed {
                        place: tree.place.clone(),
                        steps: payload,
                    });
                } else {
                    // A selected decomposed payload has independent field
                    // tokens. Even an unconstructed parent may own initialized
                    // children, so do not put these under its parent guard.
                    self.variant_payload(variants, state, tree, depth, steps)?;
                }
            }
        }
        if tree.availability != Availability::Empty {
            let release = CleanupStep::Release {
                place: tree.place.clone(),
                ty: binding.ty.clone(),
            };
            steps.push(if conditional {
                CleanupStep::IfConstructed {
                    place: tree.place.clone(),
                    steps: vec![release],
                }
            } else {
                release
            });
        }
        self.retired.push(tree.place.clone());
        Ok(())
    }
}

pub fn plan_cleanup(
    package: &Package,
    world: &World<'_>,
    acquired: &AcquiredCleanup,
    state: &State,
    receiver: &Place,
    fuel: &mut usize,
) -> Result<CleanupPlan, String> {
    plan_cleanup_with_variants(package, world, acquired, state, receiver, &[], fuel)
}

/// Variant selections are relative to receiver and must be supplied by the
/// runtime tag branch or checked pattern decomposition, never guessed from types.
pub fn plan_cleanup_with_variants(
    package: &Package,
    world: &World<'_>,
    acquired: &AcquiredCleanup,
    state: &State,
    receiver: &Place,
    variants: &[VariantSelection],
    fuel: &mut usize,
) -> Result<CleanupPlan, String> {
    plan_cleanup_with_memory(
        package, world, acquired, state, receiver, variants, None, fuel,
    )
}

pub fn plan_cleanup_with_memory(
    package: &Package,
    world: &World<'_>,
    acquired: &AcquiredCleanup,
    state: &State,
    receiver: &Place,
    variants: &[VariantSelection],
    pointers: Option<PointerMemory<'_>>,
    fuel: &mut usize,
) -> Result<CleanupPlan, String> {
    plan_cleanup_with_domains(
        package,
        world,
        acquired,
        state,
        receiver,
        variants,
        &BTreeMap::new(),
        pointers,
        fuel,
    )
}

fn plan_cleanup_with_domains(
    package: &Package,
    world: &World<'_>,
    acquired: &AcquiredCleanup,
    state: &State,
    receiver: &Place,
    variants: &[VariantSelection],
    domains: &BTreeMap<Vec<usize>, BTreeSet<usize>>,
    pointers: Option<PointerMemory<'_>>,
    fuel: &mut usize,
) -> Result<CleanupPlan, String> {
    plan_cleanup_with_domains_internal(
        package, world, acquired, state, receiver, variants, domains, pointers, None, None, fuel,
    )
}

#[allow(clippy::too_many_arguments)]
fn plan_cleanup_with_domains_internal<'a, 'w>(
    package: &'a Package,
    world: &'a World<'w>,
    acquired: &'a AcquiredCleanup,
    state: &'a State,
    receiver: &'a Place,
    variants: &'a [VariantSelection],
    domains: &'a BTreeMap<Vec<usize>, BTreeSet<usize>>,
    pointers: Option<PointerMemory<'a>>,
    missing_runtime_instances: Option<&'a mut Vec<RequiredDropInstance>>,
    access_context: Option<super::access::AccessContext<'a>>,
    fuel: &'a mut usize,
) -> Result<CleanupPlan, String> {
    step(fuel, 0)?;
    let mut seen = BTreeSet::new();
    for variant in variants {
        step(fuel, 0)?;
        *fuel = fuel
            .checked_sub(variant.fields.len())
            .ok_or("cleanup variant budget exhausted")?;
        if !seen.insert(&variant.fields) {
            return Err("duplicate cleanup variant evidence".into());
        }
    }
    // A field path through an enum is meaningful only under its selected tag.
    // Validate even evidence for moved positions; it must never leak into all
    // alternatives of a dynamic parent switch.
    let mut validation = vec![];
    for (fields, tags) in domains {
        step(fuel, fields.len().saturating_add(tags.len()))?;
        if tags.is_empty() || variants.iter().any(|v| &v.fields == fields) {
            return Err("invalid cleanup variant domain".into());
        }
        if fields.contains(&VARIANT_PATH) {
            let mut binding = acquired;
            let mut position = 0;
            let mut physical = vec![];
            while position < fields.len() {
                step(fuel, position)?;
                let children = match &binding.layout {
                    Layout::Fields(children) => children,
                    Layout::Variants(alternatives) => {
                        if fields[position] != VARIANT_PATH {
                            return Err(
                                "conditional cleanup domain requires a variant qualifier".into()
                            );
                        }
                        let tag = *fields
                            .get(position + 1)
                            .ok_or("incomplete cleanup variant qualifier")?;
                        if domains
                            .get(&fields[..position])
                            .is_some_and(|tags| !tags.contains(&tag))
                            || variants
                                .iter()
                                .any(|v| v.fields == physical && v.index != tag)
                        {
                            return Err("cleanup domain traverses an excluded variant".into());
                        }
                        position += 2;
                        alternatives
                            .get(tag)
                            .ok_or("cleanup variant index is out of bounds")?
                    }
                    Layout::Atomic => return Err("cleanup domain traverses an atomic value".into()),
                };
                let field = *fields
                    .get(position)
                    .ok_or("cleanup variant qualifier lacks a payload field")?;
                binding = children
                    .get(field)
                    .ok_or("cleanup variant domain field is out of bounds")?;
                physical.push(field);
                position += 1;
            }
            match &binding.layout {
                Layout::Variants(alternatives)
                    if tags.iter().all(|tag| *tag < alternatives.len()) =>
                {
                    ()
                }
                Layout::Variants(_) => return Err("cleanup variant index is out of bounds".into()),
                _ => return Err("cleanup variant domain does not identify an enum".into()),
            }
            continue;
        }
        for index in tags {
            step(fuel, fields.len())?;
            validation.push(VariantSelection {
                fields: fields.clone(),
                index: *index,
            });
        }
    }
    for variant in variants.iter().chain(&validation) {
        let mut binding = acquired;
        for (depth, index) in variant.fields.iter().enumerate() {
            step(fuel, depth)?;
            let fields = match &binding.layout {
                Layout::Fields(fields) => fields,
                Layout::Variants(alternatives) => {
                    let parent = variants
                        .iter()
                        .find(|v| v.fields == variant.fields[..depth])
                        .ok_or("nested cleanup variant evidence requires its enclosing variant")?;
                    alternatives
                        .get(parent.index)
                        .ok_or("cleanup variant index is out of bounds")?
                }
                Layout::Atomic => {
                    return Err("cleanup variant evidence traverses an atomic value".into());
                }
            };
            binding = fields
                .get(*index)
                .ok_or("cleanup variant evidence field is out of bounds")?;
        }
        match &binding.layout {
            Layout::Variants(alternatives) if variant.index < alternatives.len() => (),
            Layout::Variants(_) => return Err("cleanup variant index is out of bounds".into()),
            _ => return Err("cleanup variant evidence does not identify an enum".into()),
        }
    }
    let initial = state
        .cleanup_tree(receiver, fuel)
        .map_err(|e| format!("cleanup receiver: {e:?}"))?;
    let mut steps = vec![];
    if let Some(tree) = &initial {
        Planner {
            package,
            world,
            base: receiver,
            variants,
            domains,
            qualified_path: vec![],
            fuel,
            pointers,
            retired: vec![],
            variant_layouts: Default::default(),
            missing_runtime_instances,
            access_context,
        }
        .visit(acquired, state, tree, 0, &mut steps)?;
    }
    Ok(CleanupPlan {
        receiver: receiver.clone(),
        initial,
        variants: variants.to_vec(),
        steps,
    })
}

struct ActiveCleanupQuery {
    ty: Term,
    provisional: bool,
}

#[derive(Clone, Default)]
struct CleanupCacheBase {
    bindings: Vec<std::sync::Arc<AcquiredCleanup>>,
    binding_paths: std::collections::HashMap<Term, (usize, Vec<usize>)>,
    trivial_layouts: std::collections::HashMap<Term, bool>,
    verified_drops: std::collections::HashSet<(Term, DeclarationId, DeclarationId)>,
    read_footprints: std::collections::HashMap<Term, Option<CleanupReadFootprint>>,
    memory_inert_types: std::collections::HashMap<Term, bool>,
    nonrejecting_types: std::collections::HashSet<Term>,
}

/// Captured choices for one immutable program/implementation environment.
/// Field moves reuse their parent's captured subtree. This arena contains no
/// runtime environment values and cannot cross implementation worlds.
/// Reusable `CleanupSession` caches retained across fixpoint rounds and seeded
/// into parallel verification workers while the package's type definitions and
/// Drop world remain immutable.
#[derive(Clone, Default)]
pub struct CleanupCaches {
    base: Option<std::sync::Arc<CleanupCacheBase>>,
    bindings: Vec<std::sync::Arc<AcquiredCleanup>>,
    binding_paths: std::collections::HashMap<Term, (usize, Vec<usize>)>,
    trivial_layouts: std::collections::HashMap<Term, bool>,
    verified_drops: std::collections::HashSet<(Term, DeclarationId, DeclarationId)>,
    summaries: crate::memory::SummaryCache,
    read_footprints: std::collections::HashMap<Term, Option<CleanupReadFootprint>>,
    memory_inert_types: std::collections::HashMap<Term, bool>,
    nonrejecting_types: std::collections::HashSet<Term>,
}

impl CleanupCaches {
    /// Compact local entries into the shared immutable base so parallel workers
    /// fork in O(1) via `Arc::clone`.
    pub fn freeze_for_workers(&mut self) {
        self.summaries.freeze_base();
        let has_local = !self.bindings.is_empty()
            || !self.binding_paths.is_empty()
            || !self.trivial_layouts.is_empty()
            || !self.verified_drops.is_empty()
            || !self.read_footprints.is_empty()
            || !self.memory_inert_types.is_empty()
            || !self.nonrejecting_types.is_empty();
        if !has_local {
            return;
        }
        let base_arc = self
            .base
            .get_or_insert_with(|| std::sync::Arc::new(CleanupCacheBase::default()));
        let base = std::sync::Arc::make_mut(base_arc);
        let mut root_remap: Vec<Option<usize>> = vec![None; self.bindings.len()];
        for (ty, (root_idx, path)) in self.binding_paths.drain() {
            if !base.binding_paths.contains_key(&ty) {
                if let Some(binding) = self.bindings.get(root_idx) {
                    let new_idx = *root_remap[root_idx].get_or_insert_with(|| {
                        let idx = base.bindings.len();
                        base.bindings.push(std::sync::Arc::clone(binding));
                        idx
                    });
                    base.binding_paths.insert(ty, (new_idx, path));
                }
            }
        }
        self.bindings.clear();
        for (ty, trivial) in self.trivial_layouts.drain() {
            base.trivial_layouts.entry(ty).or_insert(trivial);
        }
        base.verified_drops.extend(self.verified_drops.drain());
        for (ty, fp) in self.read_footprints.drain() {
            base.read_footprints.entry(ty).or_insert(fp);
        }
        for (ty, inert) in self.memory_inert_types.drain() {
            base.memory_inert_types.entry(ty).or_insert(inert);
        }
        base.nonrejecting_types
            .extend(self.nonrejecting_types.drain());
    }

    /// O(1) worker fork sharing the immutable base with empty local delta maps.
    pub fn fork_for_worker(&self) -> Self {
        Self {
            base: self.base.clone(),
            bindings: Vec::new(),
            binding_paths: std::collections::HashMap::new(),
            trivial_layouts: std::collections::HashMap::new(),
            verified_drops: std::collections::HashSet::new(),
            summaries: self.summaries.fork_for_worker(),
            read_footprints: std::collections::HashMap::new(),
            memory_inert_types: std::collections::HashMap::new(),
            nonrejecting_types: std::collections::HashSet::new(),
        }
    }

    /// Merge only a forked worker's newly computed local deltas.
    pub fn merge_worker_delta(&mut self, mut other: Self) {
        other.base = None;
        self.summaries.merge_delta(other.summaries);
        let mut root_remap: Vec<Option<usize>> = vec![None; other.bindings.len()];
        for (ty, (root_idx, path)) in other.binding_paths {
            let exists = self.binding_paths.contains_key(&ty)
                || self
                    .base
                    .as_ref()
                    .is_some_and(|b| b.binding_paths.contains_key(&ty));
            if !exists {
                if let Some(binding) = other.bindings.get(root_idx) {
                    let new_idx = *root_remap[root_idx].get_or_insert_with(|| {
                        let idx = self.bindings.len();
                        self.bindings.push(std::sync::Arc::clone(binding));
                        idx
                    });
                    self.binding_paths.insert(ty, (new_idx, path));
                }
            }
        }
        for (ty, trivial) in other.trivial_layouts {
            if self
                .base
                .as_ref()
                .is_none_or(|b| !b.trivial_layouts.contains_key(&ty))
            {
                self.trivial_layouts.entry(ty).or_insert(trivial);
            }
        }
        for key in other.verified_drops {
            if self
                .base
                .as_ref()
                .is_none_or(|b| !b.verified_drops.contains(&key))
            {
                self.verified_drops.insert(key);
            }
        }
        for (ty, fp) in other.read_footprints {
            if self
                .base
                .as_ref()
                .is_none_or(|b| !b.read_footprints.contains_key(&ty))
            {
                self.read_footprints.entry(ty).or_insert(fp);
            }
        }
        for (ty, inert) in other.memory_inert_types {
            if self
                .base
                .as_ref()
                .is_none_or(|b| !b.memory_inert_types.contains_key(&ty))
            {
                self.memory_inert_types.entry(ty).or_insert(inert);
            }
        }
        for ty in other.nonrejecting_types {
            if self
                .base
                .as_ref()
                .is_none_or(|b| !b.nonrejecting_types.contains(&ty))
            {
                self.nonrejecting_types.insert(ty);
            }
        }
    }

    /// Retain entries unaffected by updates to `changed` runtime instances.
    /// Drop selections, layout bindings, trivial classifications, and Drop
    /// verification depend only on immutable type declarations and the Drop
    /// world, so they stay warm across rounds.
    pub fn retain_unaffected(&mut self, changed: &std::collections::HashSet<iir::InstanceKey>) {
        self.summaries.retain_unaffected(changed);
        if !changed.is_empty() {
            self.read_footprints.clear();
            self.memory_inert_types.clear();
            self.nonrejecting_types.clear();
            if let Some(base_arc) = self.base.as_mut() {
                let base = std::sync::Arc::make_mut(base_arc);
                base.read_footprints.clear();
                base.memory_inert_types.clear();
                base.nonrejecting_types.clear();
            }
        }
    }

    /// Reset footprint proofs that may become provable once newly materialized
    /// runtime Drop instances enter the graph, while preserving Drop selections.
    pub fn on_graph_extended(&mut self) {
        self.read_footprints.clear();
        self.memory_inert_types.clear();
        self.nonrejecting_types.clear();
        if let Some(base_arc) = self.base.as_mut() {
            let base = std::sync::Arc::make_mut(base_arc);
            base.read_footprints.clear();
            base.memory_inert_types.clear();
            base.nonrejecting_types.clear();
        }
    }

    /// Merge completed caches from a parallel worker operating on the same
    /// immutable package/world snapshot.
    pub fn merge_from(&mut self, other: Self) {
        self.merge_worker_delta(other);
    }
}

pub struct CleanupSession<'a, 'w> {
    declarations: std::rc::Rc<crate::declarations::Metadata<'a>>,
    source: Option<::materialization::DeclarationSource<'a>>,
    methods: crate::memory::MethodCallees,
    summaries: crate::memory::SummaryCache,
    text_provenance: crate::memory::TextProvenance,
    package: Option<&'a Package>,
    world: &'a World<'w>,
    protocol: DeclarationId,
    budget: Budget,
    cache_base: Option<std::sync::Arc<CleanupCacheBase>>,
    bindings: Vec<std::sync::Arc<AcquiredCleanup>>,
    // Paths refer only to immutable acquired trees, never runtime positions.
    binding_paths: std::collections::HashMap<Term, (usize, Vec<usize>)>,
    // Completed yes/no answers about immutable acquired layouts. A custom
    // destructor is a stable negative result, unlike a failed query.
    trivial_layouts: std::collections::HashMap<Term, bool>,
    rejection_stack: Vec<Term>,
    memory_inert_stack: Vec<ActiveCleanupQuery>,
    read_footprint_stack: Vec<ActiveCleanupQuery>,
    // Completed positive and negative proofs in this immutable package/Drop world.
    // Budget/limit exhaustion, unresolved bindings, missing runtime instances, and
    // cycle-tainted fallbacks mark active frames provisional and must never be
    // cached as negative facts.
    read_footprints: std::collections::HashMap<Term, Option<CleanupReadFootprint>>,
    memory_inert_types: std::collections::HashMap<Term, bool>,
    nonrejecting_types: std::collections::HashSet<Term>,
    verified_drops: std::collections::HashSet<(Term, DeclarationId, DeclarationId)>,
    require_runtime_instances: bool,
    missing_runtime_instances: Vec<RequiredDropInstance>,
}

impl<'a, 'w> CleanupSession<'a, 'w> {
    pub fn new(
        package: &'a Package,
        world: &'a World<'w>,
        protocol: DeclarationId,
        budget: Budget,
    ) -> Self {
        Self::with_declarations(
            std::rc::Rc::new(crate::declarations::Metadata::new(Some(package))),
            world,
            protocol,
            budget,
        )
    }

    pub(crate) fn with_declarations(
        declarations: std::rc::Rc<crate::declarations::Metadata<'a>>,
        world: &'a World<'w>,
        protocol: DeclarationId,
        budget: Budget,
    ) -> Self {
        Self::with_context(
            declarations,
            None,
            Default::default(),
            world,
            protocol,
            budget,
        )
    }

    pub(crate) fn with_context(
        declarations: std::rc::Rc<crate::declarations::Metadata<'a>>,
        source: Option<::materialization::DeclarationSource<'a>>,
        methods: crate::memory::MethodCallees,
        world: &'a World<'w>,
        protocol: DeclarationId,
        budget: Budget,
    ) -> Self {
        let package = declarations.package();
        Self {
            declarations,
            source,
            methods,
            summaries: Default::default(),
            text_provenance: crate::memory::TextProvenance::Unchecked,
            package,
            world,
            protocol,
            budget,
            cache_base: None,
            bindings: vec![],
            binding_paths: Default::default(),
            trivial_layouts: Default::default(),
            rejection_stack: vec![],
            memory_inert_stack: vec![],
            read_footprint_stack: vec![],
            read_footprints: Default::default(),
            memory_inert_types: Default::default(),
            nonrejecting_types: Default::default(),
            verified_drops: Default::default(),
            require_runtime_instances: false,
            missing_runtime_instances: vec![],
        }
    }

    pub fn with_caches(mut self, caches: CleanupCaches) -> Self {
        self.cache_base = caches.base;
        self.bindings = caches.bindings;
        self.binding_paths = caches.binding_paths;
        self.trivial_layouts = caches.trivial_layouts;
        self.verified_drops = caches.verified_drops;
        self.summaries = caches.summaries;
        self.read_footprints = caches.read_footprints;
        self.memory_inert_types = caches.memory_inert_types;
        self.nonrejecting_types = caches.nonrejecting_types;
        self
    }

    pub fn into_caches(self) -> CleanupCaches {
        CleanupCaches {
            base: self.cache_base,
            bindings: self.bindings,
            binding_paths: self.binding_paths,
            trivial_layouts: self.trivial_layouts,
            verified_drops: self.verified_drops,
            summaries: self.summaries,
            read_footprints: self.read_footprints,
            memory_inert_types: self.memory_inert_types,
            nonrejecting_types: self.nonrejecting_types,
        }
    }

    pub fn require_runtime_instances(mut self) -> Self {
        self.require_runtime_instances = true;
        self
    }

    pub fn with_text_provenance(mut self, text_provenance: crate::memory::TextProvenance) -> Self {
        self.text_provenance = text_provenance;
        self
    }

    pub fn missing_runtime_instances(&self) -> &[RequiredDropInstance] {
        &self.missing_runtime_instances
    }

    pub fn into_missing_runtime_instances(self) -> Vec<RequiredDropInstance> {
        self.missing_runtime_instances
    }

    pub fn take_missing_runtime_instances(&mut self) -> Vec<RequiredDropInstance> {
        std::mem::take(&mut self.missing_runtime_instances)
    }

    /// Plan complete cleanup for an owned subject type without a enclosing local
    /// variable, recording any unmaterialized runtime `Drop` instances.
    pub fn plan_subject(&mut self, ty: &Term, fuel: &mut usize) -> Result<CleanupPlan, String> {
        let package = self.package()?;
        <Self as crate::moves::CleanupPolicy>::acquire(self, ty, fuel)?;
        let mut shape_cache = crate::moves::OwnershipShapeCache::default();
        let shape = shape_cache.shape(package, ty, fuel)?;
        let place = Place {
            root: crate::PlaceId { owner: 0, local: 0 },
            fields: vec![],
        };
        let mut state = State::default();
        state
            .declare(place.root, &shape, true, fuel)
            .map_err(|error| {
                format!("cannot initialize dynamic subject cleanup state: {error:?}")
            })?;

        let mut types = BTreeMap::new();
        types.insert(place.root, ty.clone());
        let mut slots: BTreeMap<Place, BTreeSet<Place>> = BTreeMap::new();
        let mut next_local = 1u32;
        let mut visited_pointees = Vec::new();

        #[allow(clippy::too_many_arguments)]
        fn populate_pointers(
            package: &Package,
            declarations: &crate::declarations::Metadata<'_>,
            shape_cache: &mut crate::moves::OwnershipShapeCache,
            state: &mut State,
            types: &mut BTreeMap<crate::PlaceId, Term>,
            slots: &mut BTreeMap<Place, BTreeSet<Place>>,
            next_local: &mut u32,
            visited_pointees: &mut Vec<Term>,
            root: crate::PlaceId,
            path: &mut Vec<usize>,
            current_ty: &Term,
            depth: usize,
            fuel: &mut usize,
        ) -> Result<(), String> {
            step(fuel, depth)?;
            if depth >= 8 {
                return Ok(());
            }
            if let Term::Pointer(pointee) = current_ty {
                let target_root = crate::PlaceId {
                    owner: 0,
                    local: *next_local,
                };
                *next_local = next_local
                    .checked_add(1)
                    .ok_or("dynamic subject pointer provenance limit exceeded")?;
                let target_shape = shape_cache.shape(package, pointee, fuel)?;
                state
                    .declare(target_root, &target_shape, true, fuel)
                    .map_err(|error| {
                        format!("cannot initialize dynamic subject pointer target: {error:?}")
                    })?;
                types.insert(target_root, (**pointee).clone());
                slots
                    .entry(Place {
                        root,
                        fields: path.clone(),
                    })
                    .or_default()
                    .insert(Place {
                        root: target_root,
                        fields: vec![],
                    });
                if !visited_pointees.contains(pointee.as_ref()) {
                    visited_pointees.push((**pointee).clone());
                    let mut inner_path = Vec::new();
                    populate_pointers(
                        package,
                        declarations,
                        shape_cache,
                        state,
                        types,
                        slots,
                        next_local,
                        visited_pointees,
                        target_root,
                        &mut inner_path,
                        pointee,
                        depth + 1,
                        fuel,
                    )?;
                    visited_pointees.pop();
                }
                return Ok(());
            }
            match layout_in(package, Some(declarations), current_ty, fuel)? {
                Layout::Atomic | Layout::Variants(_) => {}
                Layout::Fields(fields) => {
                    for (index, field_ty) in fields.iter().enumerate() {
                        path.push(index);
                        populate_pointers(
                            package,
                            declarations,
                            shape_cache,
                            state,
                            types,
                            slots,
                            next_local,
                            visited_pointees,
                            root,
                            path,
                            field_ty,
                            depth + 1,
                            fuel,
                        )?;
                        path.pop();
                    }
                }
            }
            Ok(())
        }

        let mut root_path = Vec::new();
        populate_pointers(
            package,
            self.declarations.as_ref(),
            &mut shape_cache,
            &mut state,
            &mut types,
            &mut slots,
            &mut next_local,
            &mut visited_pointees,
            place.root,
            &mut root_path,
            ty,
            0,
            fuel,
        )?;
        let enum_domains = BTreeMap::new();
        let pointer_conditions = BTreeMap::new();
        let memory = super::access::PointerMemory {
            types: &types,
            slots: &slots,
            enum_domains: &enum_domains,
            pointer_conditions: &pointer_conditions,
            retired: &[],
            env: None,
        };
        <Self as crate::moves::CleanupPolicy>::plan_with_memory(
            self,
            ty,
            &state,
            &place,
            &[],
            Some(memory),
            fuel,
        )
    }

    pub(super) fn mark_active_read_queries_provisional(&mut self) {
        for frame in &mut self.read_footprint_stack {
            frame.provisional = true;
        }
        for frame in &mut self.memory_inert_stack {
            frame.provisional = true;
        }
    }

    fn package(&self) -> Result<&'a Package, String> {
        self.package
            .ok_or_else(|| "cleanup session requires package metadata".to_string())
    }

    fn find<'b>(
        &'b self,
        ty: &Term,
        fuel: &mut usize,
    ) -> Result<Option<&'b AcquiredCleanup>, String> {
        Self::find_in_bindings_with_base(
            &self.bindings,
            &self.binding_paths,
            self.cache_base.as_deref(),
            ty,
            fuel,
        )
    }

    fn find_in_bindings_with_base<'b>(
        bindings: &'b [std::sync::Arc<AcquiredCleanup>],
        binding_paths: &std::collections::HashMap<Term, (usize, Vec<usize>)>,
        base: Option<&'b CleanupCacheBase>,
        ty: &Term,
        fuel: &mut usize,
    ) -> Result<Option<&'b AcquiredCleanup>, String> {
        crate::memory::bound_type(ty, fuel)?;
        step(fuel, 0)?;
        let (table, root, path) = if let Some((root, path)) = binding_paths.get(ty) {
            (bindings, *root, path)
        } else if let Some(base) = base
            && let Some((root, path)) = base.binding_paths.get(ty)
        {
            (base.bindings.as_slice(), *root, path)
        } else {
            return Ok(None);
        };
        let mut binding: &'b AcquiredCleanup = table[root].as_ref();
        let mut indices = path.iter();
        while let Some(index) = indices.next() {
            step(fuel, 0)?;
            binding = match &binding.layout {
                Layout::Fields(fields) => &fields[*index],
                Layout::Variants(variants) => {
                    let field = indices
                        .next()
                        .ok_or("invalid acquired cleanup variant path")?;
                    &variants[*index][*field]
                }
                Layout::Atomic => return Err("invalid acquired cleanup atomic path".into()),
            };
        }
        Ok(Some(binding))
    }
}

impl crate::moves::CleanupPolicy for CleanupSession<'_, '_> {
    fn has_provisional_dependencies(&self) -> bool {
        !self.missing_runtime_instances.is_empty()
    }

    fn is_trivial(&mut self, ty: &Term, fuel: &mut usize) -> Result<bool, String> {
        crate::memory::bound_type(ty, fuel)?;
        if let Some(trivial) = self
            .trivial_layouts
            .get(ty)
            .or_else(|| self.cache_base.as_ref().and_then(|b| b.trivial_layouts.get(ty)))
        {
            return Ok(*trivial);
        }
        self.acquire(ty, fuel)?;
        let binding = self.find(ty, fuel)?.ok_or("missing acquired cleanup")?;
        let mut trivial = true;
        binding.visit_components(fuel, &mut |_, resolution, _| {
            trivial &= matches!(resolution, Resolution::NoCustomDrop(_));
            Ok(())
        })?;
        self.trivial_layouts.insert(ty.clone(), trivial);
        Ok(trivial)
    }

    fn is_memory_inert(&mut self, ty: &Term, fuel: &mut usize) -> Result<bool, String> {
        crate::memory::bound_type(ty, fuel)?;
        if let Some(&inert) = self.memory_inert_types.get(ty).or_else(|| {
            self.cache_base
                .as_ref()
                .and_then(|b| b.memory_inert_types.get(ty))
        }) {
            return Ok(inert);
        }
        for active in &self.memory_inert_stack {
            crate::memory::bound_type(&active.ty, fuel)?;
            if active.ty == *ty {
                self.mark_active_read_queries_provisional();
                return Ok(false);
            }
        }
        if self.memory_inert_stack.len() >= 64 {
            return Err("cleanup memory proof nesting budget exhausted".into());
        }
        self.memory_inert_stack.push(ActiveCleanupQuery {
            ty: ty.clone(),
            provisional: false,
        });
        let result = (|| {
            let package = self.package()?;
            let Some(footprint) = self.read_footprint(ty, fuel)? else {
                return Ok(false);
            };
            for access in footprint.root_accesses(package, fuel)? {
                step(fuel, 0)?;
                // Only receiver-local reads can omit external caller mapping.
                // Actual cleanup still checks field availability and Copy.
                if !access.target.through.is_empty() {
                    return Ok(false);
                }
            }
            Ok(true)
        })();
        let frame = self
            .memory_inert_stack
            .pop()
            .ok_or_else(|| "unbalanced cleanup memory inert stack".to_string())?;
        if frame.provisional || result.is_err() {
            self.mark_active_read_queries_provisional();
        }
        match &result {
            Ok(true) => {
                crate::memory::bound_type(ty, fuel)?;
                self.memory_inert_types.insert(ty.clone(), true);
            }
            Ok(false) if !frame.provisional => {
                crate::memory::bound_type(ty, fuel)?;
                self.memory_inert_types.insert(ty.clone(), false);
            }
            _ => {}
        }
        result
    }

    fn cleanup_reads(
        &mut self,
        ty: &Term,
        fuel: &mut usize,
    ) -> Result<Option<Vec<crate::memory::Access>>, String> {
        let package = self.package()?;
        self.read_footprint(ty, fuel)?
            .map(|footprint| footprint.root_accesses(package, fuel))
            .transpose()
    }

    fn check_error_embedding(
        &mut self,
        source: &Term,
        target: &Term,
        fuel: &mut usize,
    ) -> Result<(), String> {
        crate::memory::bound_type(source, fuel)?;
        crate::memory::bound_type(target, fuel)?;
        if source == target {
            return Ok(());
        }
        self.acquire(source, fuel)?;
        let binding = self.find(source, fuel)?.ok_or("missing acquired cleanup")?;
        // Payload owners survive embedding unchanged. Only the enclosing
        // result's responsibility would otherwise disappear.
        if matches!(binding.resolution, Resolution::NoCustomDrop(_)) {
            Ok(())
        } else {
            Err("error embedding requires explicit Drop responsibility transfer for the source result".into())
        }
    }

    fn may_reject(&mut self, ty: &Term, fuel: &mut usize) -> Result<bool, String> {
        crate::memory::bound_type(ty, fuel)?;
        if self.nonrejecting_types.contains(ty)
            || self
                .cache_base
                .as_ref()
                .is_some_and(|b| b.nonrejecting_types.contains(ty))
        {
            return Ok(false);
        }
        for active in &self.rejection_stack {
            crate::memory::bound_type(active, fuel)?;
            if active == ty {
                self.mark_active_read_queries_provisional();
                return Ok(true);
            }
        }
        if self.rejection_stack.len() >= 64 {
            return Err("cleanup rejection nesting budget exhausted".into());
        }
        self.acquire(ty, fuel)?;
        let binding = self.find(ty, fuel)?.ok_or("missing acquired cleanup")?;
        let mut methods = vec![];
        let mut unresolved = false;
        binding.visit_components(fuel, &mut |_, resolution, fuel| {
            match resolution {
                Resolution::NoCustomDrop(_) => {}
                Resolution::Selected(selected) => {
                    for argument in &selected.method.arguments {
                        crate::memory::bound_type(argument, fuel)?;
                    }
                    crate::memory::bound_type(&selected.subject, fuel)?;
                    methods.push((
                        selected.method.body,
                        selected.method.arguments.clone(),
                        selected.subject.clone(),
                    ));
                }
                _ => unresolved = true,
            }
            Ok(())
        })?;
        if unresolved {
            self.mark_active_read_queries_provisional();
            return Ok(true);
        }
        if self.require_runtime_instances {
            let _ = self.package()?;
            let mut missing_instance = false;
            for (method, arguments, subject) in &methods {
                if self
                    .declarations
                    .runtime_instance_body_checked_unmetered(*method, arguments)
                    .map_err(str::to_owned)?
                    .is_none()
                {
                    record_missing_runtime_instance(
                        &mut self.missing_runtime_instances,
                        *method,
                        arguments,
                        subject,
                        fuel,
                    )?;
                    missing_instance = true;
                }
            }
            if missing_instance {
                self.mark_active_read_queries_provisional();
                return Ok(true);
            }
        }
        self.rejection_stack.push(ty.clone());
        let result = (|| {
            let package = self.package()?;
            // Keep the contextual memory summary: it can resolve code identities
            // which the structural rejection scan intentionally leaves unknown.
            // If retirement is its only uncertainty, inspect nested cleanup
            // against this same captured implementation world.
            let mut rejection =
                crate::rejection::Cache::with_declarations(self.declarations.clone());
            let source = self.source;
            let declarations = self.declarations.clone();
            let text_provenance = self.text_provenance;
            for (method, arguments, _) in methods {
                let summary = crate::memory::infer_in_package_with_full_context(
                    package,
                    method,
                    &arguments,
                    text_provenance,
                    source,
                    Some(&mut self.methods),
                    Some(declarations.as_ref()),
                    &mut self.summaries,
                    None,
                    fuel,
                )?;
                if summary.may_reject
                    && rejection
                        .function_may_reject_with_cleanup(
                            method,
                            &arguments,
                            fuel,
                            &mut |ty, fuel| self.may_reject(ty, fuel),
                        )
                        .map_err(str::to_owned)?
                {
                    return Ok(true);
                }
            }
            Ok(false)
        })();
        self.rejection_stack.pop();
        if matches!(result, Ok(false)) {
            crate::memory::bound_type(ty, fuel)?;
            self.nonrejecting_types.insert(ty.clone());
        }
        result
    }

    fn acquire(&mut self, ty: &Term, fuel: &mut usize) -> Result<(), String> {
        if self.find(ty, fuel)?.is_none() {
            let package = self.package()?;
            let binding =
                acquire_cleanup(package, self.world, self.protocol, ty, self.budget, fuel)?;
            // Build the index transactionally: an exhausted indexing budget
            // must not publish a partially registered acquisition.
            fn index(
                binding: &AcquiredCleanup,
                path: &mut Vec<usize>,
                output: &mut Vec<(Term, Vec<usize>)>,
                fuel: &mut usize,
                depth: usize,
            ) -> Result<(), String> {
                step(fuel, depth)?;
                crate::memory::bound_type(&binding.ty, fuel)?;
                *fuel = fuel
                    .checked_sub(path.len())
                    .ok_or("cleanup index budget exhausted")?;
                output.push((binding.ty.clone(), path.clone()));
                match &binding.layout {
                    Layout::Atomic => (),
                    Layout::Fields(fields) => {
                        for (field, child) in fields.iter().enumerate() {
                            path.push(field);
                            index(child, path, output, fuel, depth + 1)?;
                            path.pop();
                        }
                    }
                    Layout::Variants(variants) => {
                        for (variant, fields) in variants.iter().enumerate() {
                            step(fuel, depth)?;
                            path.push(variant);
                            for (field, child) in fields.iter().enumerate() {
                                path.push(field);
                                index(child, path, output, fuel, depth + 1)?;
                                path.pop();
                            }
                            path.pop();
                        }
                    }
                }
                Ok(())
            }
            let mut paths = vec![];
            index(&binding, &mut vec![], &mut paths, fuel, 0)?;
            let root = self.bindings.len();
            self.bindings.push(std::sync::Arc::new(binding));
            for (ty, path) in paths {
                self.binding_paths.entry(ty).or_insert((root, path));
            }
        }
        Ok(())
    }

    fn plan(
        &mut self,
        ty: &Term,
        state: &State,
        place: &Place,
        variants: &[VariantSelection],
        fuel: &mut usize,
    ) -> Result<CleanupPlan, String> {
        self.plan_with_memory(ty, state, place, variants, None, fuel)
    }

    fn plan_with_domains(
        &mut self,
        ty: &Term,
        state: &State,
        place: &Place,
        variants: &[VariantSelection],
        domains: &BTreeMap<Vec<usize>, BTreeSet<usize>>,
        pointers: Option<PointerMemory<'_>>,
        fuel: &mut usize,
    ) -> Result<CleanupPlan, String> {
        let package = self.package()?;
        let binding = Self::find_in_bindings_with_base(
            &self.bindings,
            &self.binding_paths,
            self.cache_base.as_deref(),
            ty,
            fuel,
        )?
        .ok_or("cleanup responsibility has no acquired binding")?;
        let access_context = super::access::AccessContext {
            declarations: self.declarations.as_ref(),
            source: self.source,
            methods: &mut self.methods,
            summaries: &mut self.summaries,
            verified_drops_base: self.cache_base.as_ref().map(|b| &b.verified_drops),
            verified_drops: &mut self.verified_drops,
            text_provenance: self.text_provenance,
        };
        plan_cleanup_with_domains_internal(
            package,
            self.world,
            binding,
            state,
            place,
            variants,
            domains,
            pointers,
            self.require_runtime_instances
                .then_some(&mut self.missing_runtime_instances),
            Some(access_context),
            fuel,
        )
    }

    fn plan_with_memory(
        &mut self,
        ty: &Term,
        state: &State,
        place: &Place,
        variants: &[VariantSelection],
        pointers: Option<PointerMemory<'_>>,
        fuel: &mut usize,
    ) -> Result<CleanupPlan, String> {
        self.plan_with_domains(ty, state, place, variants, &BTreeMap::new(), pointers, fuel)
    }

    fn field_env_requirements(
        &mut self,
        ty: &Term,
        fuel: &mut usize,
    ) -> Result<BTreeMap<Vec<usize>, Vec<super::DropEnvRequirement>>, String> {
        fn collect(
            binding: &AcquiredCleanup,
            path: &mut Vec<usize>,
            out: &mut BTreeMap<Vec<usize>, Vec<super::DropEnvRequirement>>,
            fuel: &mut usize,
            depth: usize,
        ) -> Result<(), String> {
            step(fuel, depth)?;
            if let Resolution::Selected(selected) = &binding.resolution
                && !selected.env_requirements.is_empty()
            {
                out.insert(path.clone(), selected.env_requirements.clone());
            }
            match &binding.layout {
                Layout::Atomic | Layout::Variants(_) => Ok(()),
                Layout::Fields(fields) => {
                    for (index, field) in fields.iter().enumerate() {
                        path.push(index);
                        collect(field, path, out, fuel, depth + 1)?;
                        path.pop();
                    }
                    Ok(())
                }
            }
        }
        self.acquire(ty, fuel)?;
        let binding = self.find(ty, fuel)?.ok_or("missing acquired cleanup")?;
        let mut out = BTreeMap::new();
        collect(binding, &mut Vec::new(), &mut out, fuel, 0)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tuple_layout_tests {
    use super::*;
    use nir::normal_forms::{Head, Role};

    #[test]
    fn cleanup_layout_bounds_expanded_fields_and_preserves_variant_positions() {
        use nir::program::{Enum, Struct, Variant, VariantShape};
        use nir::{DeclarationId, Primitive, Sort};
        let id = |local| DeclarationId { package: 9, local };
        let parameter = Term::Rigid {
            declaration: id(2),
            sort: Sort::Type,
        };
        let argument = Term::Record(
            (0..32)
                .map(|i| (format!("field{i}"), Term::Primitive(Primitive::Bool)))
                .collect(),
        );
        let ty = Term::Nominal {
            declaration: id(1),
            arguments: vec![argument.clone()],
        };
        for enumeration in [false, true] {
            let mut package = Package::default();
            if enumeration {
                package.enums.push(Enum {
                    declaration: id(1),
                    name: "Choices".into(),
                    type_parameters: vec![id(2)],
                    parameter_types: vec![Term::Primitive(Primitive::Type)],
                    requirements: vec![],
                    capabilities: vec![],
                    groups: vec![],
                    encoding: None,
                    symbol_encoding: None,
                    is_intrinsic: false,
                    variants: vec![
                        Variant {
                            name: "first".into(),
                            shape: VariantShape::Unit,
                            fields: vec![],
                        },
                        Variant {
                            name: "wide".into(),
                            shape: VariantShape::Tuple,
                            fields: vec![parameter.clone(); 64],
                        },
                        Variant {
                            name: "third".into(),
                            shape: VariantShape::Unit,
                            fields: vec![],
                        },
                        Variant {
                            name: "last".into(),
                            shape: VariantShape::Tuple,
                            fields: vec![Term::Primitive(Primitive::Bool)],
                        },
                    ],
                });
            } else {
                package.structs.push(Struct {
                    declaration: id(1),
                    name: "Fields".into(),
                    type_parameters: vec![id(2)],
                    parameter_types: vec![Term::Primitive(Primitive::Type)],
                    requirements: vec![],
                    capabilities: vec![],
                    fields: (0..64)
                        .map(|i| (format!("slot{i}"), parameter.clone()))
                        .collect(),
                    packed: nir::program::PackedMode::None,
                });
            }
            let failure = layout(&package, &ty, &mut 2000)
                .err()
                .expect("expanded field copies must consume budget");
            assert!(failure.contains("budget"), "{failure}");
            let expanded = layout(&package, &ty, &mut 100_000).unwrap();
            match expanded {
                Layout::Fields(fields) if !enumeration => {
                    assert_eq!(fields, vec![argument.clone(); 64])
                }
                Layout::Variants(variants) if enumeration => {
                    assert_eq!(
                        variants,
                        vec![
                            vec![],
                            vec![argument.clone(); 64],
                            vec![],
                            vec![Term::Primitive(Primitive::Bool)]
                        ]
                    );
                }
                _ => panic!("layout changed nominal kind"),
            }
            let invalid = Term::Nominal {
                declaration: id(1),
                arguments: vec![Term::Bool(true)],
            };
            let failure = layout(&package, &invalid, &mut 100_000).unwrap_err();
            assert!(!failure.contains("budget"), "{failure}");
            layout(&package, &ty, &mut 100_000).unwrap();
        }
    }

    #[test]
    fn cleanup_tuple_layout_uses_trusted_identity_and_preserves_fields() {
        let id = nir::DeclarationId {
            package: 9,
            local: 1,
        };
        let fields = vec![
            Term::Primitive(nir::Primitive::Bool),
            Term::Primitive(nir::Primitive::U8),
        ];
        let ty = Term::NormalForm {
            head: id,
            sort: nir::Sort::Type,
            arguments: vec![Term::NominalValue {
                ty: Box::new(Term::NormalForm {
                    head: nir::DeclarationId {
                        package: 9,
                        local: 2,
                    },
                    sort: nir::Sort::Type,
                    arguments: vec![Term::Primitive(nir::Primitive::Type)],
                }),
                variant: None,
                fields: fields.clone(),
            }],
        };
        let mut package = Package {
            normal_forms: vec![
                Head {
                    collector: None,
                    declaration: id,
                    role: Role::Tuple,
                    parameters: vec![nir::normal_forms::Parameter {
                        declaration: nir::DeclarationId {
                            package: 9,
                            local: 3,
                        },
                        binding: nir::program::LocalId { owner: 1, index: 0 },
                        kind: nir::normal_forms::Kind::Value,
                        ty: Term::NormalForm {
                            head: nir::DeclarationId {
                                package: 9,
                                local: 2,
                            },
                            sort: nir::Sort::Type,
                            arguments: vec![Term::Primitive(nir::Primitive::Type)],
                        },
                    }],
                    requirements: vec![],
                },
                Head {
                    collector: None,
                    declaration: nir::DeclarationId {
                        package: 9,
                        local: 2,
                    },
                    role: nir::normal_forms::Role::TypeList,
                    requirements: vec![],
                    parameters: vec![nir::normal_forms::Parameter {
                        declaration: nir::DeclarationId {
                            package: 9,
                            local: 4,
                        },
                        binding: nir::program::LocalId { owner: 2, index: 0 },
                        kind: nir::normal_forms::Kind::Type,
                        ty: Term::Primitive(nir::Primitive::Type),
                    }],
                },
            ]
            .into(),
            ..Default::default()
        };
        nir::normal_forms::validate(&package).unwrap();
        let Layout::Fields(actual) = layout(&package, &ty, &mut 1000).unwrap() else {
            panic!("tuple layout");
        };
        assert_eq!(actual, fields);
        assert!(layout(&package, &ty, &mut 0).is_err());
        package.normal_forms[0].role = Role::Opaque;
        assert!(layout(&package, &ty, &mut 1000).is_err());
    }
}

#[cfg(test)]
mod verified_drop_cache_tests {
    use super::*;
    use crate::{PlaceId, implementation::ImplementationHead, moves::CleanupPolicy, ptc::Context};
    use nir::program::{
        Expr, ExprKind, Function, FunctionDeclaration, Implementation, SourceRange, Struct, Trait,
        TraitPhase,
    };

    #[test]
    fn cleanup_session_caches_verified_drop_declarations_only_on_success() {
        let id = |local| DeclarationId { package: 1, local };
        let drop_trait_id = id(1);
        let self_param = id(2);
        let member_id = id(3);
        let struct_id = id(4);
        let impl_id = id(5);
        let body_id = id(6);
        let source = SourceRange { start: 0, end: 1 };
        let void = Term::Primitive(Primitive::Void);
        let struct_ty = Term::Nominal {
            declaration: struct_id,
            arguments: vec![],
        };
        let self_param_ty = Term::Pointer(Box::new(Term::Rigid {
            declaration: self_param,
            sort: Sort::Type,
        }));
        let concrete_sig = Term::Function {
            parameters: vec![Parameter {
                sort: Sort::Runtime,
                ty: Term::Pointer(Box::new(struct_ty.clone())),
            }],
            result: Box::new(void.clone()),
        };
        let receiver_binding = LocalId { owner: 1, index: 0 };
        let mut package = Package {
            structs: vec![Struct {
                capabilities: vec![],
                packed: nir::program::PackedMode::None,
                declaration: struct_id,
                name: "Owned".into(),
                type_parameters: vec![],
                parameter_types: vec![],
                fields: vec![],
                requirements: vec![],
            }]
            .into(),
            traits: vec![Trait {
                comptime_only: false,
                parameter_types: vec![],
                associated: vec![],
                requirements: vec![],
                capabilities: vec![],
                type_parameters: vec![],
                declaration: drop_trait_id,
                parents: vec![],
                self_parameter: self_param,
                name: "Drop".into(),
                methods: vec![MethodContract {
                    source,
                    phase: TraitPhase::Runtime,
                    is_quote: false,
                    is_optional: false,
                    pure: false,
                    is_unsafe: false,
                    is_spec: false,
                    type_arguments: vec![],
                    type_parameters: vec![],
                    capabilities: vec![],
                    program: ProgramContract::default(),
                    parameter_bindings: vec![receiver_binding],
                    by_value_receiver: false,
                    by_reference_receiver: true,
                    declaration: member_id,
                    name: "drop".into(),
                    signature: nir::code_interfaces::MethodSignature::Callable(Term::Function {
                        parameters: vec![Parameter {
                            sort: Sort::Runtime,
                            ty: self_param_ty,
                        }],
                        result: Box::new(void.clone()),
                    }),
                    requirements: vec![],
                    default: None,
                }],
            }]
            .into(),
            implementations: vec![Implementation {
                phases: Default::default(),
                parameter_types: vec![],
                associated: vec![],
                associated_initializers: vec![],
                interface_arguments: vec![],
                capabilities: vec![],
                type_parameters: vec![],
                requirements: vec![],
                declaration: impl_id,
                subject: struct_ty.clone(),
                interface: Some(drop_trait_id),
                methods: vec![("drop".into(), body_id)],
            }]
            .into(),
            functions: vec![Function {
                interface: FunctionDeclaration {
                    source,
                    phase: FunctionPhase::Runtime,
                    inline: false,
                    pure: false,
                    is_unsafe: false,
                    preconditions: vec![],
                    postconditions: vec![],
                    outcomes: None,
                    result_reachability: vec![],
                    result_binding: None,
                    result_type_binder: None,
                    result_guarantees: vec![],
                    entry_snapshots: vec![],
                    capabilities: vec![],
                    requirements: vec![],
                    type_parameters: vec![],
                    declaration: body_id,
                    name: "drop".into(),
                    parameters: vec![receiver_binding],
                    env_parameters: vec![],
                    defaults: vec![],
                    signature: concrete_sig,
                },
                body: Expr {
                    source,
                    ty: void,
                    kind: ExprKind::Unit,
                },
                runtime_deliveries: Default::default(),
            }]
            .into(),
            ..Default::default()
        };
        package.structs[0]
            .fields
            .push(("flag".into(), Term::Primitive(Primitive::Bool)));
        let mut index = crate::implementation::Index::default();
        index.sync_nominal_layouts(&package.structs, &package.enums, &package.newtypes);
        index
            .insert(
                ImplementationHead {
                    parameter_types: vec![],
                    type_parameters: vec![],
                    requirements: vec![],
                    declaration: impl_id,
                    interface: Some(drop_trait_id),
                    interface_arguments: vec![],
                    subject: struct_ty.clone(),
                },
                Budget::default(),
            )
            .unwrap();
        let context = Context::default();
        let world = World {
            index: &index,
            implementations: &package.implementations,
            traits: &package.traits,
            assumptions: &[],
            context: &context,
        };
        let mut session = CleanupSession::new(&package, &world, drop_trait_id, Budget::default());
        session.acquire(&struct_ty, &mut 10_000).unwrap();

        let place = Place {
            root: PlaceId { owner: 0, local: 0 },
            fields: vec![],
        };
        let mut state = State::default();
        state
            .declare(
                place.root,
                &Shape::Fields(vec![Shape::Value]),
                true,
                &mut 10_000,
            )
            .unwrap();

        // Exhaustion during cold access check must not cache a verified declaration.
        assert!(
            session
                .plan(&struct_ty, &state, &place, &[], &mut 15)
                .is_err()
        );
        assert!(session.verified_drops.is_empty());

        let mut cold_fuel = 10_000;
        session
            .plan(&struct_ty, &state, &place, &[], &mut cold_fuel)
            .unwrap();
        let cold_cost = 10_000 - cold_fuel;
        assert_eq!(session.verified_drops.len(), 1);

        let mut warm_fuel = 10_000;
        session
            .plan(&struct_ty, &state, &place, &[], &mut warm_fuel)
            .unwrap();
        let warm_cost = 10_000 - warm_fuel;
        assert!(
            warm_cost < cold_cost,
            "warm cost {warm_cost} should be strictly less than cold cost {cold_cost}"
        );
    }

    #[test]
    fn cleanup_session_caches_non_readonly_read_footprints_only_when_complete() {
        use nir::program::Literal;

        let id = |local| DeclarationId { package: 1, local };
        let drop_trait_id = id(1);
        let self_param = id(2);
        let member_id = id(3);
        let writer_id = id(4);
        let impl_id = id(5);
        let body_id = id(6);
        let source = SourceRange { start: 0, end: 1 };
        let void = Term::Primitive(Primitive::Void);
        let bool_ty = Term::Primitive(Primitive::Bool);
        let ptr_bool_ty = Term::Pointer(Box::new(bool_ty.clone()));
        let ptr_ptr_bool_ty = Term::Pointer(Box::new(ptr_bool_ty.clone()));
        let writer_ty = Term::Nominal {
            declaration: writer_id,
            arguments: vec![],
        };
        let ptr_writer_ty = Term::Pointer(Box::new(writer_ty.clone()));
        let self_param_ty = Term::Pointer(Box::new(Term::Rigid {
            declaration: self_param,
            sort: Sort::Type,
        }));
        let concrete_sig = Term::Function {
            parameters: vec![Parameter {
                sort: Sort::Runtime,
                ty: ptr_writer_ty.clone(),
            }],
            result: Box::new(void.clone()),
        };
        let receiver_binding = LocalId { owner: 1, index: 0 };
        let package = Package {
            structs: vec![Struct {
                capabilities: vec![],
                packed: nir::program::PackedMode::None,
                declaration: writer_id,
                name: "Writer".into(),
                type_parameters: vec![],
                parameter_types: vec![],
                fields: vec![("target".into(), ptr_bool_ty.clone())],
                requirements: vec![],
            }]
            .into(),
            traits: vec![Trait {
                comptime_only: false,
                parameter_types: vec![],
                associated: vec![],
                requirements: vec![],
                capabilities: vec![],
                type_parameters: vec![],
                declaration: drop_trait_id,
                parents: vec![],
                self_parameter: self_param,
                name: "Drop".into(),
                methods: vec![MethodContract {
                    source,
                    phase: TraitPhase::Runtime,
                    is_quote: false,
                    is_optional: false,
                    pure: false,
                    is_unsafe: false,
                    is_spec: false,
                    type_arguments: vec![],
                    type_parameters: vec![],
                    capabilities: vec![],
                    program: ProgramContract::default(),
                    parameter_bindings: vec![receiver_binding],
                    by_value_receiver: false,
                    by_reference_receiver: true,
                    declaration: member_id,
                    name: "drop".into(),
                    signature: nir::code_interfaces::MethodSignature::Callable(Term::Function {
                        parameters: vec![Parameter {
                            sort: Sort::Runtime,
                            ty: self_param_ty,
                        }],
                        result: Box::new(void.clone()),
                    }),
                    requirements: vec![],
                    default: None,
                }],
            }]
            .into(),
            implementations: vec![Implementation {
                phases: Default::default(),
                parameter_types: vec![],
                associated: vec![],
                associated_initializers: vec![],
                interface_arguments: vec![],
                capabilities: vec![],
                type_parameters: vec![],
                requirements: vec![],
                declaration: impl_id,
                subject: writer_ty.clone(),
                interface: Some(drop_trait_id),
                methods: vec![("drop".into(), body_id)],
            }]
            .into(),
            functions: vec![Function {
                interface: FunctionDeclaration {
                    source,
                    phase: FunctionPhase::Runtime,
                    inline: false,
                    pure: false,
                    is_unsafe: false,
                    preconditions: vec![],
                    postconditions: vec![],
                    outcomes: None,
                    result_reachability: vec![],
                    result_binding: None,
                    result_type_binder: None,
                    result_guarantees: vec![],
                    entry_snapshots: vec![],
                    capabilities: vec![],
                    requirements: vec![],
                    type_parameters: vec![],
                    declaration: body_id,
                    name: "drop".into(),
                    parameters: vec![receiver_binding],
                    env_parameters: vec![],
                    defaults: vec![],
                    signature: concrete_sig,
                },
                body: Expr {
                    source,
                    ty: void,
                    kind: ExprKind::WritePointer {
                        pointer: Box::new(Expr {
                            source,
                            ty: ptr_bool_ty,
                            kind: ExprKind::ReadPointer(Box::new(Expr {
                                source,
                                ty: ptr_ptr_bool_ty,
                                kind: ExprKind::PointerField {
                                    pointer: Box::new(Expr {
                                        source,
                                        ty: ptr_writer_ty,
                                        kind: ExprKind::Local(receiver_binding),
                                    }),
                                    declaration: writer_id,
                                    index: 0,
                                },
                            })),
                        }),
                        value: Box::new(Expr {
                            source,
                            ty: bool_ty,
                            kind: ExprKind::Literal(Literal::Bool(true)),
                        }),
                    },
                },
                runtime_deliveries: Default::default(),
            }]
            .into(),
            ..Default::default()
        };
        let mut index = crate::implementation::Index::default();
        index.sync_nominal_layouts(&package.structs, &package.enums, &package.newtypes);
        index
            .insert(
                ImplementationHead {
                    parameter_types: vec![],
                    type_parameters: vec![],
                    requirements: vec![],
                    declaration: impl_id,
                    interface: Some(drop_trait_id),
                    interface_arguments: vec![],
                    subject: writer_ty.clone(),
                },
                Budget::default(),
            )
            .unwrap();
        let context = Context::default();
        let world = World {
            index: &index,
            implementations: &package.implementations,
            traits: &package.traits,
            assumptions: &[],
            context: &context,
        };

        // Missing runtime instances make read_footprint / is_memory_inert provisional:
        // neither negative result may enter the session cache.
        let mut strict_session =
            CleanupSession::new(&package, &world, drop_trait_id, Budget::default())
                .require_runtime_instances();
        assert!(
            !strict_session
                .is_memory_inert(&writer_ty, &mut 10_000)
                .unwrap()
        );
        assert!(!strict_session.missing_runtime_instances().is_empty());
        assert!(strict_session.read_footprints.is_empty());
        assert!(strict_session.memory_inert_types.is_empty());

        // Budget exhaustion during inference must fail and must never cache None/false.
        let mut session = CleanupSession::new(&package, &world, drop_trait_id, Budget::default());
        session.acquire(&writer_ty, &mut 10_000).unwrap();
        assert!(session.is_memory_inert(&writer_ty, &mut 10).is_err());
        assert!(session.read_footprints.is_empty());
        assert!(session.memory_inert_types.is_empty());

        // Completed proof establishes non-inert / None and caches both cleanly.
        let mut cold_fuel = 10_000;
        assert!(!session.is_memory_inert(&writer_ty, &mut cold_fuel).unwrap());
        let cold_cost = 10_000 - cold_fuel;
        assert_eq!(session.read_footprints.get(&writer_ty), Some(&None));
        assert_eq!(session.memory_inert_types.get(&writer_ty), Some(&false));

        let mut warm_inert_fuel = 10_000;
        assert!(
            !session
                .is_memory_inert(&writer_ty, &mut warm_inert_fuel)
                .unwrap()
        );
        let warm_inert_cost = 10_000 - warm_inert_fuel;
        assert!(
            warm_inert_cost < cold_cost,
            "warm is_memory_inert cost {warm_inert_cost} should be less than cold {cold_cost}"
        );

        let mut warm_read_fuel = 10_000;
        assert_eq!(
            session
                .read_footprint(&writer_ty, &mut warm_read_fuel)
                .unwrap(),
            None
        );
        let warm_read_cost = 10_000 - warm_read_fuel;
        assert!(
            warm_read_cost < cold_cost,
            "warm read_footprint cost {warm_read_cost} should be less than cold {cold_cost}"
        );

        assert!(session.is_memory_inert(&writer_ty, &mut 0).is_err());
        assert!(session.read_footprint(&writer_ty, &mut 0).is_err());
    }
}
