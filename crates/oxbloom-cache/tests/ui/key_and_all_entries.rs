use oxbloom_cache::{Cache, cache_evict};

struct Users {
    users: Cache,
}

impl Users {
    #[cache_evict(cache = self.users, key = id, all_entries)]
    async fn delete(&self, id: u64) -> Result<(), String> {
        let _ = id;
        Ok(())
    }
}

fn main() {}
