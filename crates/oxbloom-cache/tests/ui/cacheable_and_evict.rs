use oxbloom_cache::{Cache, cache_evict, cacheable};

struct Users {
    users: Cache,
}

impl Users {
    #[cacheable(cache = self.users, key = id)]
    #[cache_evict(cache = self.users, key = id)]
    async fn user(&self, id: u64) -> Result<u64, String> {
        Ok(id)
    }
}

fn main() {}
