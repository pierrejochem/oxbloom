use oxbloom_cache::{Cache, cacheable};
use oxbloom_security::{AccessDenied, method_security};

fn keep(_: Option<&oxbloom_security::Authentication>, _: &u64) -> bool {
    true
}

struct Users {
    users: Cache,
}

#[method_security]
impl Users {
    #[post_filter(custom = keep)]
    #[cfg_attr(all(), cacheable(cache = self.users, key = 1))]
    async fn all(&self) -> Result<Vec<u64>, AccessDenied> {
        Ok(vec![1])
    }
}

fn main() {}
