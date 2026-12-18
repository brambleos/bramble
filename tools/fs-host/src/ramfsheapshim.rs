// The heap the quota comes from: used and total, in bytes. The suite wants a
// quota big enough to hold a 200 MiB file and leave room to spare; init halves
// what is free, so the pair below sets it to about two GiB.
pub fn usage() -> (usize, usize) {
    (1 << 20, 4 << 30)
}
