use oxbloom_cache::{Cache, cacheable};
use oxbloom_security::{AccessDenied, method_security, pre_authorize};

struct Users {
    users: Cache,
}

#[method_security]
impl Users {
    #[cfg_attr(all(), pre_authorize(role = "ADMIN"))]
    #[cacheable(cache = self.users, key = id)]
    async fn user(&self, id: u64) -> Result<u64, AccessDenied> {
        Ok(id)
    }
}

fn main() {}
