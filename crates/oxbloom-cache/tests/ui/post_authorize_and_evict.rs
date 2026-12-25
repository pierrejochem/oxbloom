use oxbloom_cache::{Cache, cache_evict};
use oxbloom_security::{AccessDenied, method_security};

struct Users {
    users: Cache,
}

#[method_security]
impl Users {
    #[post_authorize(authenticated)]
    #[cache_evict(cache = self.users, key = id)]
    async fn user(&self, id: u64) -> Result<u64, AccessDenied> {
        Ok(id)
    }
}

fn main() {}
