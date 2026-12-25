use oxbloom_cache::{Cache, cache_evict};
use oxbloom_security::{AccessDenied, method_security};

struct Users {
    users: Cache,
}

#[method_security]
impl Users {
    #[cfg_attr(all(), cache_evict(cache = self.users, key = id))]
    #[pre_authorize(role = "ADMIN")]
    async fn user(&self, id: u64) -> Result<u64, AccessDenied> {
        Ok(id)
    }
}

fn main() {}
