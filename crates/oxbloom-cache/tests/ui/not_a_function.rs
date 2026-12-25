use oxbloom_cache::cacheable;

#[cacheable(cache = CACHE, key = 1)]
struct Users;

fn main() {}
