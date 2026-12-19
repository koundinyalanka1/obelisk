use super::*;
use crate::devices::sio::{ACK_LOW, Sio0};

const ACK: Option<u32> = Some(ACK_DELAY);

fn image(card: &mut Card) -> &mut [u8] {
    card.image.as_mut_slice()
}

/// Sends `bytes` after /CS falls and returns each reply; `None` where the
/// card was silent.
fn transact(card: &mut Card, bytes: &[u8]) -> Vec<Reply> {
    card.release();
    bytes.iter().map(|&tx| card.exchange(tx).unwrap()).collect()
}

fn replies(bytes: &[Reply]) -> Vec<u8> {
    bytes.iter().map(|r| r.unwrap().0).collect()
}

fn pattern(seed: u8) -> [u8; SECTOR] {
    core::array::from_fn(|i| (i as u8).wrapping_mul(37) ^ seed)
}

fn write(card: &mut Card, sector: u16, data: &[u8; SECTOR], checksum: u8) -> Vec<Reply> {
    let [msb, lsb] = sector.to_be_bytes();
    let mut tx = vec![0x81, WRITE, 0, 0, msb, lsb];
    tx.extend_from_slice(data);
    tx.extend([checksum, 0, 0, 0]);
    transact(card, &tx)
}

fn checksum(sector: u16, data: &[u8]) -> u8 {
    let [msb, lsb] = sector.to_be_bytes();
    data.iter().fold(msb ^ lsb, |sum, byte| sum ^ byte)
}

#[test]
fn a_new_card_is_formatted_as_psx_spx_describes() {
    let mut card = Card::new().unwrap();
    let image = image(&mut card);
    let frame = |n: usize| &image[n * SECTOR..(n + 1) * SECTOR];
    assert_eq!(&frame(0)[..2], b"MC");
    assert!(frame(0)[2..0x7f].iter().all(|&b| b == 0));
    assert_eq!(frame(0)[0x7f], 0x0e);
    for n in 1..16 {
        let mut free = [0; SECTOR];
        free[0] = 0xa0;
        free[8..10].fill(0xff);
        free[0x7f] = 0xa0;
        assert_eq!(frame(n), free, "directory frame {n}");
    }
    // As the SCPH-5501 shell formats them: no broken sector, and FFFFh at
    // 08h-09h.
    for n in 16..36 {
        let mut none = [0; SECTOR];
        none[..4].fill(0xff);
        none[8..10].fill(0xff);
        assert_eq!(frame(n), none, "broken-sector frame {n}");
    }
    for n in 36..63 {
        assert!(frame(n).iter().all(|&b| b == 0xff), "frame {n}");
    }
    assert_eq!(frame(63), frame(0));
    assert!(image[64 * SECTOR..].iter().all(|&b| b == 0));
    // Every sealed frame XORs to zero, checksum included.
    for n in (0..36).chain([63]) {
        assert_eq!(frame(n).iter().fold(0, |sum, b| sum ^ b), 0, "frame {n}");
    }
}

#[test]
fn a_read_returns_the_sector_its_checksum_and_47h() {
    let mut card = Card::new().unwrap();
    let data = pattern(0x5a);
    image(&mut card)[0x3ff * SECTOR..].copy_from_slice(&data);
    let mut tx = vec![0x81, READ, 0, 0, 0x03, 0xff];
    tx.resize(140, 0);
    tx.push(0);
    let r = transact(&mut card, &tx);
    let mut expected = vec![0xff, 0x08, 0x5a, 0x5d, 0x00, 0x03, 0x5c, 0x5d, 0x03, 0xff];
    expected.extend_from_slice(&data);
    expected.extend([checksum(0x3ff, &data), 0x47]);
    assert_eq!(replies(&r[..140]), expected);
    // /ACK after every byte but the last, late after the seventh.
    for (i, reply) in r[..140].iter().enumerate() {
        let delay = match i {
            6 => Some(ACK_DELAY + READ_DELAY),
            139 => None,
            _ => ACK,
        };
        assert_eq!(reply.unwrap().1, delay, "byte {i}");
    }
    // Done: silent until /CS rises. A read leaves FLAG alone.
    assert_eq!(r[140], None);
    assert_eq!(replies(&transact(&mut card, &[0x81, READ])), [0xff, 0x08]);
}

#[test]
fn a_write_lands_whole_at_its_end_byte_and_clears_flag_bit_3() {
    let mut card = Card::new().unwrap();
    let data = pattern(0xc3);
    let sector = 0x3f;
    let before = image(&mut card)[sector * SECTOR..][..SECTOR].to_vec();
    let [msb, lsb] = (sector as u16).to_be_bytes();
    let mut tx = vec![0x81, WRITE, 0, 0, msb, lsb];
    tx.extend_from_slice(&data);
    tx.extend([checksum(sector as u16, &data), 0, 0]);
    card.release();
    let r: Vec<Reply> = tx.iter().map(|&b| card.exchange(b).unwrap()).collect();
    // Nothing reaches the image before the end byte.
    assert_eq!(image(&mut card)[sector * SECTOR..][..SECTOR], before[..]);
    let end = card.exchange(0).unwrap();
    assert_eq!(end, Some((0x47, None)));
    assert_eq!(image(&mut card)[sector * SECTOR..][..SECTOR], data);
    // Each byte from the MSB on echoes the one before it.
    let mut expected = vec![0xff, 0x08, 0x5a, 0x5d, 0x00];
    expected.extend(&tx[4..tx.len() - 3]);
    expected.extend([0x5c, 0x5d]);
    assert_eq!(replies(&r), expected);
    assert!(r.iter().all(|reply| reply.unwrap().1 == ACK));
    assert_eq!(card.exchange(0).unwrap(), None);
    assert_eq!(replies(&transact(&mut card, &[0x81, GET_ID])), [0xff, 0x00]);
}

#[test]
fn bad_checksums_and_sectors_change_nothing() {
    let mut card = Card::new().unwrap();
    let data = pattern(1);
    let original = image(&mut card).to_vec();
    let r = write(&mut card, 2, &data, checksum(2, &data) ^ 1);
    assert_eq!(r[137], Some((0x4e, None)));
    let r = write(&mut card, 0x400, &data, checksum(0x400, &data));
    assert_eq!(r[137], Some((0xff, None)));
    assert_eq!(image(&mut card), &original[..]);
    // FLAG still reports a card nobody has written to.
    assert_eq!(replies(&transact(&mut card, &[0x81, READ])), [0xff, 0x08]);
}

#[test]
fn get_id_and_refusals() {
    let mut card = Card::new().unwrap();
    let r = transact(&mut card, &[0x81, GET_ID, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        replies(&r[..10]),
        [0xff, 0x08, 0x5a, 0x5d, 0x5c, 0x5d, 0x04, 0x00, 0x00, 0x80]
    );
    assert_eq!(r[9].unwrap().1, None);
    assert_eq!(r[10], None);
    // A pad's address leaves the card silent.
    assert_eq!(transact(&mut card, &[0x01, 0x42]), [None, None]);
    card.release();
    card.exchange(0x81).unwrap();
    assert_eq!(card.exchange(0x58), Err(Unsupported));
    card.release();
    for tx in [0x81, READ, 0, 0, 0x04] {
        card.exchange(tx).unwrap();
    }
    assert_eq!(card.exchange(0x00), Err(Unsupported));
}

#[test]
fn through_sio0_the_seventh_read_byte_acks_late_and_reset_keeps_the_card() {
    let mut sio = Sio0::new().unwrap();
    sio.write(8, 2, 0x0d).unwrap();
    sio.write(14, 2, 0x88).unwrap();
    sio.write(10, 2, 0x1003).unwrap();
    let ptr = sio.card_ptr();
    let byte = 0x88 * 8;
    for (k, tx) in [0x81, READ, 0, 0, 0, 0x01, 0].into_iter().enumerate() {
        sio.write(0, 1, u32::from(tx)).unwrap();
        sio.advance(byte).unwrap();
        sio.read(0, 1).unwrap();
        let delay = if k == 6 {
            ACK_DELAY + READ_DELAY
        } else {
            ACK_DELAY
        };
        sio.advance(delay - 1).unwrap();
        assert_eq!(sio.read(4, 2).unwrap() & 0x80, 0, "byte {k}");
        sio.advance(1).unwrap();
        assert!(sio.take_irq_edge(), "byte {k}");
        sio.advance(ACK_LOW).unwrap();
        sio.write(10, 2, 0x1013).unwrap();
    }
    // Write sector 3: the frontend sees it at once, and a reset keeps the
    // card, its address and its cleared FLAG.
    sio.write(10, 2, 0).unwrap();
    let card = sio.card.as_mut().unwrap();
    let data = pattern(9);
    let r = write(card, 3, &data, checksum(3, &data));
    assert_eq!(r[137], Some((0x47, None)));
    assert_eq!(
        unsafe { core::slice::from_raw_parts(ptr.add(3 * SECTOR), SECTOR) },
        data
    );
    sio.reset();
    assert_eq!(sio.card_ptr(), ptr);
    let card = sio.card.as_mut().unwrap();
    assert_eq!(image(card)[3 * SECTOR..][..SECTOR], data);
    assert_eq!(replies(&transact(card, &[0x81, READ])), [0xff, 0x00]);
}
