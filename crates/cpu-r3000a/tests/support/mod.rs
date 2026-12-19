use cpu_r3000a::{Bus, BusFault, PlainMemory, Width};

pub(crate) struct Ram {
    pub(crate) fetches: core::cell::Cell<usize>,
    pub(crate) bytes: [u8; 512],
}

impl Ram {
    pub(crate) fn with_words(offset: usize, words: &[u32]) -> Self {
        let mut ram = Self {
            bytes: [0; 512],
            fetches: core::cell::Cell::new(0),
        };
        ram.put_words(offset, words);
        ram
    }

    pub(crate) fn put_words(&mut self, offset: usize, words: &[u32]) {
        let dest = &mut self.bytes[offset..offset + std::mem::size_of_val(words)];
        for (chunk, word) in dest.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
    }

    fn offset(addr: u32) -> usize {
        match addr >> 29 {
            4 | 5 => (addr & 0x1fff_ffff) as usize,
            _ => addr as usize,
        }
    }

    fn load<const N: usize>(&self, addr: u32) -> Result<[u8; N], BusFault> {
        self.bytes
            .get(Self::offset(addr)..)
            .and_then(|tail| tail.first_chunk())
            .copied()
            .ok_or(BusFault::Unmapped)
    }

    fn dest<const N: usize>(&mut self, addr: u32) -> Result<&mut [u8; N], BusFault> {
        self.bytes
            .get_mut(Self::offset(addr)..)
            .and_then(|tail| tail.first_chunk_mut())
            .ok_or(BusFault::Unmapped)
    }
}

impl PlainMemory for Ram {
    fn instruction(&self, pc: u32) -> Option<u32> {
        self.fetches.set(self.fetches.get() + 1);
        Some(u32::from_le_bytes(self.load(pc).ok()?))
    }

    fn ram_word_mut(&mut self, address: u32) -> Option<&mut [u8; 4]> {
        self.dest(address).ok()
    }

    fn ram_word_id(&self, address: u32) -> Option<usize> {
        self.is_ram(address).then_some(Self::offset(address))
    }

    fn is_ram(&self, address: u32) -> bool {
        Self::offset(address) < self.bytes.len()
    }
}

impl Bus for Ram {
    fn fetch32(&mut self, addr: u32) -> Result<u32, BusFault> {
        Ok(u32::from_le_bytes(self.load(addr)?))
    }

    fn read(&mut self, addr: u32, width: Width) -> Result<u32, BusFault> {
        match width {
            Width::Byte => Ok(u32::from(self.load::<1>(addr)?[0])),
            Width::Half => Ok(u32::from(u16::from_le_bytes(self.load(addr)?))),
            Width::Word => Ok(u32::from_le_bytes(self.load(addr)?)),
        }
    }

    fn write(&mut self, addr: u32, width: Width, value: u32) -> Result<(), BusFault> {
        match width {
            Width::Byte => *self.dest(addr)? = [value as u8],
            Width::Half => *self.dest(addr)? = (value as u16).to_le_bytes(),
            Width::Word => *self.dest(addr)? = value.to_le_bytes(),
        }
        Ok(())
    }

    fn write_masked32(&mut self, addr: u32, value: u32, lanes: u8) -> Result<(), BusFault> {
        if addr & 3 != 0 || lanes & !0x0f != 0 {
            return Err(BusFault::Unsupported);
        }
        let dest = self.dest::<4>(addr)?;
        for (lane, byte) in value.to_le_bytes().into_iter().enumerate() {
            if lanes & (1 << lane) != 0 {
                dest[lane] = byte;
            }
        }
        Ok(())
    }
}
