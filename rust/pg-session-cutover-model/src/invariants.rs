use crate::*;

impl Model {
    /// Report violated bounds, including missed receipts after the event has been read.
    pub fn violations(&self) -> Vec<Invariant> {
        let mut out = Vec::new();
        let late = |e: &&Evt| e.binding && e.age > self.at(e, |b| b.bound_secs);
        // The age stops at receipt, so an alarm, a late receipt or a mode change cannot
        // erase the original deadline miss.
        let mut overdue = self.events.iter().filter(late);
        if overdue.clone().any(|e| {
            e.operator_at
                .is_none_or(|at| at > self.at(e, |b| b.bound_secs))
        }) {
            out.push(Invariant::UrgentBound);
        }
        if overdue.next().is_some() {
            out.push(Invariant::SessionBound);
        }
        // A stopped role with no slot left owes the explicit alarm one pass after the
        // obligation started; the lack of a launchable slot never masks the miss.
        if (self.asleep_age > Params::ticks(self.p.supervisor_secs) && self.unattended())
            || self.exhaustion_due()
        {
            out.push(Invariant::Unattended);
        }
        out
    }
}
