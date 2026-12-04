//! Readback and mutation fences for fleet rollout.
use super::{Backend, Context, Direction, Fault, Step};

pub(super) fn observe<T>(mut read: impl FnMut() -> Result<T, Fault>) -> Result<T, Fault> {
    match read() {
        Err(Fault::Unknown(_)) => read(),
        other => other,
    }
}

pub(super) fn readback(backend: &mut impl Backend, context: Context<'_>) -> Result<bool, Fault> {
    if context.step == Step::VerifyMerge && requires_exact_tip(context) {
        require_exact_tip(backend, context)?;
    }
    if context.step == Step::MigrateSchema && context.direction == Direction::Forward {
        let schema = observe(|| backend.schema(context))?;
        if schema.applied != schema.required || !schema.constraints_verified {
            return Ok(false);
        }
    }
    observe(|| backend.readback(context))
}

fn migration_pre(backend: &mut impl Backend, c: Context<'_>) -> Result<(), Fault> {
    let schema = observe(|| backend.schema(c))?;
    if schema.applied > schema.required {
        return Err(Fault::Refused(
            "applied schema is newer than the migration target".into(),
        ));
    }
    Ok(())
}

fn requires_exact_tip(c: Context<'_>) -> bool {
    c.direction == Direction::Forward
        && matches!(
            c.step,
            Step::VerifyMerge | Step::SyncOtherHosts | Step::HostSyncController
        )
}

fn require_exact_tip(backend: &mut impl Backend, c: Context<'_>) -> Result<(), Fault> {
    if !observe(|| backend.exact_tip(c))? {
        return Err(Fault::Refused(format!(
            "{} {}: trusted upstream tip differs from the landed revision for {:?}",
            c.hostname, c.revision, c.step
        )));
    }
    Ok(())
}

pub(super) fn pre(backend: &mut impl Backend, c: Context<'_>) -> Result<(), Fault> {
    observe(|| backend.pre(c))?;
    if c.step == Step::MigrateSchema {
        migration_pre(backend, c)?;
    }
    if requires_exact_tip(c) {
        require_exact_tip(backend, c)?;
    }
    Ok(())
}

pub(super) fn mutation(backend: &mut impl Backend, c: Context<'_>) -> Result<(), Fault> {
    if c.step == Step::VerifyMerge {
        return Ok(());
    }
    if c.step == Step::MigrateSchema {
        migration_pre(backend, c)?;
    }
    if requires_exact_tip(c) {
        if c.step == Step::SyncOtherHosts {
            // The tip can drift while a previous role is syncing.
            require_exact_tip(backend, c)?;
            backend.prepare_tree(c)?;
        }
        require_exact_tip(backend, c)?;
    }
    if c.step == Step::TreeAndKeeper {
        observe(|| backend.check_keeper_memory(c))?;
        let changed = backend.prepare_tree(c)?;
        if !changed && c.direction == Direction::Rollback {
            return Ok(());
        }
        let schema = observe(|| backend.schema(c))?;
        if schema.applied < schema.required || !schema.constraints_verified {
            return Err(Fault::Refused(format!(
                "restart schema proof refused: applied {}, code needs {}, constraints verified {}",
                schema.applied, schema.required, schema.constraints_verified
            )));
        }
        // Tree and schema checks can take time, so sample memory at the restart boundary.
        observe(|| backend.check_keeper_memory(c))?;
    }
    backend.mutate(c)
}
