//! Close the gap between an asynchronous run admission and its first
//! durable checkpoint. No mutex is held during guest execution or I/O.
use super::*;

// An absent entry is idle, zero blocks admission during removal and a
// positive count tracks requests that can still create their first record.
pub(super) type Admissions = Arc<Mutex<BTreeMap<String, usize>>>;

#[must_use]
pub struct PolicyRunGuard {
    runs: Admissions,
    package: String,
}

impl Drop for PolicyRunGuard {
    fn drop(&mut self) {
        let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = runs.get_mut(&self.package) {
            if *count > 1 {
                *count -= 1;
            } else {
                runs.remove(&self.package);
            }
        }
    }
}

impl HostKernel {
    /// Acquire before checking the durable store. Keep until lifecycle
    /// publication, rollback or cancellation.
    pub fn freeze_policy_runs(&self, package: &str) -> RuntimeResult<PolicyRunGuard> {
        self.access_policy(package, true)
    }

    fn access_policy(&self, package: &str, freeze: bool) -> RuntimeResult<PolicyRunGuard> {
        let mut runs = self
            .policy_runs
            .lock()
            .map_err(|_| RuntimeError::Other("policy admission unavailable".into()))?;
        match runs.get_mut(package) {
            Some(count) if !freeze && *count > 0 => *count += 1,
            Some(_) => return Err(RuntimeError::Other("policy in use".into())),
            None => {
                runs.insert(package.into(), usize::from(!freeze));
            }
        }
        Ok(PolicyRunGuard {
            runs: self.policy_runs.clone(),
            package: package.into(),
        })
    }
}

impl ScopedHostApi {
    pub fn admit_policy_run(&self) -> RuntimeResult<PolicyRunGuard> {
        let token = self.kernel.access_policy(self.package_id(), false)?;
        // Check the live activation after joining the admission set. A
        // delayed request may have arrived before an uninstall finished.
        if !self.is_current() || !self.kernel.retains_policy(&self.manifest)? {
            return Err(RuntimeError::Other("policy unavailable".into()));
        }
        Ok(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_new_record_and_uninstall_cannot_both_pass_their_preflight() {
        let host = HostKernel::new("desktop");
        let run = host.access_policy("example", false).unwrap();
        let another = host.clone().access_policy("example", false).unwrap();
        assert!(host.freeze_policy_runs("example").is_err());
        drop(run);
        assert!(host.freeze_policy_runs("example").is_err());
        drop(another);
        let uninstall = host.freeze_policy_runs("example").unwrap();
        assert!(host.access_policy("example", false).is_err());
        assert!(host.freeze_policy_runs("example").is_err());
        let unrelated = host.access_policy("different", false).unwrap();
        drop(uninstall);
        let retry = host.access_policy("example", false).unwrap();
        drop((retry, unrelated));
        assert!(host.policy_runs.lock().unwrap().is_empty());
    }
}
