//! What is kept of jobs that are over, and for how long.

use std::fs;
use std::time::{Duration, SystemTime};

use super::record::Jobs;
use crate::settings::Settings;

/// Whoever asked for a job may still be about to read its end and its log.
const FRESH: Duration = Duration::from_secs(10 * 60);

/// Removes jobs that ended more than `keep_days` ago, and then the logs beyond `keep_mb` of those that
/// ended first. The result of a job whose log had to go can still be asked for.
pub fn tidy(jobs: &Jobs, settings: &Settings) {
    tidy_listed(jobs, settings, jobs.by_last_word());
}

/// The times in the list are only for the order: since it was made, a job may have ended.
fn tidy_listed(jobs: &Jobs, settings: &Settings, listed: Vec<(SystemTime, u64)>) {
    let days = Duration::from_secs(settings.keep_days.saturating_mul(24 * 60 * 60));
    let mut room = settings.keep_mb.saturating_mul(1_000_000);
    let size = |id| fs::symlink_metadata(jobs.log(id)).map_or(0, |data| data.len());
    let mut ended = Vec::new();
    for (_, id) in listed {
        // What cannot be removed now has another chance after the next job.
        if jobs.may_be_live(id) {
            room = room.saturating_sub(size(id));
            continue;
        }
        let last_word = jobs.last_word(id).unwrap_or_else(|_| SystemTime::now());
        let age = SystemTime::now().duration_since(last_word);
        let age = age.unwrap_or_default();
        if age > days.max(FRESH) {
            if jobs.can_remove(id, FRESH) {
                let _ = fs::remove_dir_all(jobs.folder(id));
            } else {
                room = room.saturating_sub(size(id));
            }
        } else {
            ended.push((id, age));
        }
    }
    for (id, age) in ended {
        let size = size(id);
        if size > room && age > FRESH && jobs.can_remove(id, FRESH) {
            let _ = fs::remove_file(jobs.log(id));
        }
        room = room.saturating_sub(size);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const DAY: u64 = 24 * 60;
    use crate::job::record::{Own, State, tests::record};
    use crate::ledger::built_in_settings;

    /// A pool with jobs whose logs have these sizes in thousands of bytes, which ended this many minutes
    /// ago. The numbers begin at 1.
    fn pool(name: &str, ended: &[(usize, u64)]) -> (PathBuf, Jobs, Vec<Own>) {
        let pool = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        fs::create_dir(&pool).unwrap();
        let jobs = Jobs::of_directory(&pool);
        let mut owns = Vec::new();
        for (index, (size, minutes)) in ended.iter().enumerate() {
            let own = jobs
                .create(record(index as u64 + 1, State::Passed))
                .unwrap();
            fs::write(jobs.log(own.record.id()), vec![b'x'; size * 1000]).unwrap();
            let path = jobs.folder(own.record.id()).join("record.json");
            let time = SystemTime::now() - Duration::from_secs(minutes * 60);
            let file = fs::File::options().write(true).open(path).unwrap();
            file.set_modified(time).unwrap();
            owns.push(own);
        }
        (pool, jobs, owns)
    }

    fn logs(jobs: &Jobs) -> Vec<u64> {
        let mut numbers = jobs.numbers();
        numbers.retain(|id| jobs.log(*id).exists());
        numbers
    }

    #[test]
    fn old_jobs_go_and_live_ones_stay() {
        let (pool, jobs, mut owns) = pool(
            "machine-lock-keep-days",
            &[(1, 9 * DAY), (1, 9 * DAY), (1, 6 * DAY)],
        );
        let live = owns.remove(0);
        drop(owns);
        let limits = built_in_settings();
        tidy(&jobs, &limits);
        assert_eq!(jobs.numbers(), [1, 3]);
        drop(live);
        tidy(&jobs, &limits);
        assert_eq!(jobs.numbers(), [3]);
        fs::remove_dir_all(pool).unwrap();
    }

    #[test]
    fn nobody_loses_the_end_of_a_job_that_was_just_over() {
        let (pool, jobs, owns) = pool("machine-lock-keep-none", &[(1, 1), (1, 11)]);
        drop(owns);
        let mut limits = built_in_settings();
        (limits.keep_days, limits.keep_mb) = (0, 0);
        tidy(&jobs, &limits);
        assert_eq!((jobs.numbers(), logs(&jobs)), (vec![1], vec![1]));
        fs::remove_dir_all(pool).unwrap();
    }

    #[test]
    fn nobody_loses_the_end_of_a_job_that_ended_during_the_tidying() {
        let (pool, jobs, mut owns) = pool("machine-lock-keep-during", &[(1, 11)]);
        let mut limits = built_in_settings();
        limits.keep_days = 0;
        let listed = jobs.by_last_word();
        owns.remove(0).save_end(|| {});
        tidy_listed(&jobs, &limits, listed);
        assert_eq!(jobs.numbers(), [1]);
        fs::remove_dir_all(pool).unwrap();
    }

    #[test]
    fn a_job_whose_supervisor_died_gets_the_same_time_for_its_log() {
        let (pool, jobs, mut owns) = pool("machine-lock-keep-interrupted", &[(1, 60)]);
        let mut own = owns.pop().unwrap();
        own.record.result = None;
        own.record.starts();
        own.save().unwrap();
        let old = SystemTime::now() - Duration::from_secs(60 * 60);
        fs::File::options()
            .write(true)
            .open(jobs.folder(1).join("record.json"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let requests = pool.join("requests");
        fs::create_dir(&requests).unwrap();
        let lease = fs::File::create(requests.join("1.lease")).unwrap();
        lease.lock().unwrap();
        drop(own);

        let mut limits = built_in_settings();
        limits.keep_mb = 0;
        let detected = jobs.folder(1).join("found-ended");
        let marker = fs::File::options().write(true).open(&detected).unwrap();
        marker.set_modified(old).unwrap();
        drop(marker);
        tidy(&jobs, &limits);
        assert_eq!(logs(&jobs), [1]);
        assert_eq!(fs::metadata(&detected).unwrap().len(), 1);
        drop(lease);
        tidy(&jobs, &limits);
        assert_eq!(logs(&jobs), [1]);
        assert_eq!(fs::metadata(&detected).unwrap().len(), 0);
        assert_eq!(jobs.look(1).unwrap().state(), State::Interrupted);
        limits.keep_days = 0;
        tidy(&jobs, &limits);
        assert_eq!(logs(&jobs), [1]);
        fs::File::options()
            .write(true)
            .open(detected)
            .unwrap()
            .set_modified(old)
            .unwrap();
        tidy(&jobs, &limits);
        assert!(jobs.numbers().is_empty());
        fs::remove_dir_all(pool).unwrap();
    }

    /// The supervisor was killed, and the command still has its place in the pool.
    #[test]
    fn a_job_stays_as_long_as_its_command_may_run() {
        let ended = [(1, 9 * DAY), (1, 9 * DAY), (1, 9 * DAY)];
        let (pool, jobs, owns) = pool("machine-lock-keep-live", &ended);
        drop(owns);
        let requests = pool.join("requests");
        fs::create_dir(&requests).unwrap();
        let lease = fs::File::create(requests.join("1.lease")).unwrap();
        lease.lock().unwrap();
        // Nobody can tell what this one is.
        fs::create_dir(requests.join("2.lease")).unwrap();
        tidy(&jobs, &built_in_settings());
        assert_eq!((jobs.numbers(), logs(&jobs)), (vec![1, 2], vec![1, 2]));
        drop(lease);
        tidy(&jobs, &built_in_settings());
        assert_eq!(jobs.numbers(), [2]);
        fs::remove_dir_all(pool).unwrap();
    }

    #[test]
    fn the_first_to_end_makes_room_first_and_old_jobs_take_none() {
        let ended = [(400, 20), (400, 60), (400, 40), (900, 9 * DAY)];
        let (pool, jobs, owns) = pool("machine-lock-keep-order", &ended);
        drop(owns);
        let mut limits = built_in_settings();
        limits.keep_mb = 1;
        tidy(&jobs, &limits);
        assert_eq!((jobs.numbers(), logs(&jobs)), (vec![1, 2, 3], vec![1, 3]));
        fs::remove_dir_all(pool).unwrap();
    }

    #[test]
    fn the_oldest_logs_make_room_and_their_results_stay() {
        let sizes = [(400, 60), (400, 60), (400, 60), (400, 60), (900, 1)];
        let (pool, jobs, mut owns) = pool("machine-lock-keep-mb", &sizes);
        let live = owns.remove(0);
        drop(owns);
        let mut limits = built_in_settings();
        limits.keep_mb = 1;
        // The last one has just ended. It takes most of the room, and is not removed itself.
        tidy(&jobs, &limits);
        assert_eq!(logs(&jobs), [1, 5]);
        assert_eq!(jobs.look(2).unwrap().state(), State::Passed);
        drop(live);
        tidy(&jobs, &limits);
        assert_eq!(logs(&jobs), [5]);
        fs::remove_dir_all(pool).unwrap();
    }
}
