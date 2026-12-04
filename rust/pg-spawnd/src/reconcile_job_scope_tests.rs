use super::*;

pub(crate) fn fixture_job(run: &str) -> std::os::windows::io::OwnedHandle {
    use pg_worker_core::run::group::{job_name, unit_name};
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::CreateJobObjectW;

    let name: Vec<u16> = job_name(&unit_name(run))
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: default security attributes and a NUL-terminated name from this fixture.
    let handle = unsafe { CreateJobObjectW(std::ptr::null(), name.as_ptr()) };
    assert!(!handle.is_null(), "{}", std::io::Error::last_os_error());
    // SAFETY: the successful creation returned a handle owned by this caller.
    unsafe { OwnedHandle::from_raw_handle(handle) }
}

use pg_worker_core::run::{
    record::new_run_id,
    slot_bind::{StartProof, Started},
};

#[test]
fn job_scopes_answer_from_the_run_job_object() {
    let run = new_run_id();
    assert_eq!(JobScopes.scope_started(&run), Started::No);
    let job = fixture_job(&run);
    assert_eq!(JobScopes.scope_started(&run), Started::Yes);
    drop(job);
    assert_eq!(JobScopes.scope_started(&run), Started::No);
}
