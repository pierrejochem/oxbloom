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
    #[pre_filter(arg = ids, custom = keep)]
    #[cacheable(cache = self.users, key = ids.len())]
    async fn some(&self, ids: Vec<u64>) -> Result<Vec<u64>, AccessDenied> {
        Ok(ids)
    }
}

fn main() {}
