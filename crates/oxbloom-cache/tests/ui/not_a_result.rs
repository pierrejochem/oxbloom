use oxbloom_cache::{Cache, cacheable};

struct Users {
    users: Cache,
}

impl Users {
    #[cacheable(cache = self.users, key = id)]
    async fn user(&self, id: u64) -> Option<u64> {
        Some(id)
    }
}

fn main() {}
