// The one slice of the kernel's vfs the ramfs module talks to: the dentry
// cache. The host suite runs the file system without the tree above it, so
// every forget is a no-op and nothing ever reads a stale answer.
pub mod names {
    pub fn forget_attrs(_id: usize) {}
    pub fn forget_name(_parent: usize, _name: &str) {}
    pub fn forget_dir(_id: usize) {}
}
