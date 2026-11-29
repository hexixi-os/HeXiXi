//! HeXiXi Layer 0 architecture-independent memory management types.
//!
//! Architectural guarantees (see `docs/ARCHITECTURE.md` §2.2 & §2.3):
//! - `#![forbid(unsafe_code)]`
//! - Zero dependency on hardware registers, `#[cfg(target_arch)]`, or upper crates.
//! - Pure `core` + `bitflags`, directly testable on the host via `cargo test -p hx-mm-types`.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

mod addr;
mod flags;
mod page_table;
mod range;

pub use addr::{
    PhysAddr, PhysPageNum, VirtAddr, VirtPageNum, PAGE_SIZE, PAGE_SIZE_BITS, PAGE_TABLE_LEVELS,
    PA_BITS_MAX, PPN_BITS_MAX, PTE_PER_PAGE, VA_BITS, VPN_BITS,
};
pub use flags::{MapPerm, MapPermission, PTEFlags, PteCodec, PteFlags, RawPte};
pub use page_table::{GenericPageTable, MapError, PageTableMemory, ReclaimedTables};
pub use range::{PPNRange, SimpleRange, SimpleRangeIterator, StepByOne, VPNRange};
