//! What is kept of jobs that are over, and for how long.

use std::fs;
use std::io;
use std::time::{Duration, SystemTime};

use super::record::Jobs;
use crate::settings::Settings;

/// Whoever asked for a job may still be about to read its log.
const FRESH: Duration = Duration::from_secs(10 * 60);

/// Removes jobs that ended more than `keep_days` ago, and the oldest logs beyond `keep_mb`. The result
/// of a job whose log had to go can still be asked for.
pub fn tidy(jobs: &Jobs, settings: &Settings) {
    let oldest = Duration::from_secs(settings.keep_days.saturating_mul(24 * 60 * 60));
    let mut room = settings.keep_mb.saturating_mul(1_000_000);
    for id in jobs.numbers() {
        // Newest first, so the room is for the newest. What is live takes room and stays.
        let size = fs::metadata(jobs.log(id)).map_or(0, |data| data.len());
        let fits = size <= room;
        room = room.saturating_sub(size);
        if jobs.is_supervised(id) {
            continue;
        }
        let Ok(age) = age(jobs, id) else {
            continue;
        };
        // What cannot be removed now has another chance after the next job.
        if age > oldest {
            let _ = fs::remove_dir_all(jobs.folder(id));
        } else if !fits && age > FRESH {
            let _ = fs::remove_file(jobs.log(id));
        }
    }
}

/// The time since the last word about the job. A folder without a record is of a job that is just
/// being made, or whose supervisor was killed in that moment.
fn age(jobs: &Jobs, id: u64) -> io::Result<Duration> {
    let folder = jobs.folder(id);
    let data = fs::metadata(folder.join("record.json")).or_else(|_| fs::metadata(folder))?;
    let age = SystemTime::now().duration_since(data.modified()?);
    Ok(age.unwrap_or_default())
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
        assert_eq!(jobs.numbers(), [3, 1]);
        drop(live);
        tidy(&jobs, &limits);
        assert_eq!(jobs.numbers(), [3]);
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
        assert_eq!(logs(&jobs), [5, 1]);
        assert_eq!(jobs.look(2).unwrap().state(), State::Passed);
        drop(live);
        tidy(&jobs, &limits);
        assert_eq!(logs(&jobs), [5]);
        fs::remove_dir_all(pool).unwrap();
    }
}
