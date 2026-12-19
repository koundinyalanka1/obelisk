//! RTPS data/control register results from the SCPH-5501 GDV sweep:
//! https://psx.wiki/tests/raw/20260927T0000Z-5501a-card-g3/gteres/03GDV.txt
//! Values are quotient measurements, not reciprocals from the implementation.

use super::*;

// H=FFFF, Z=8000+n*80h; H=5A5A, Z=803F+n*80h. Both end with Z=FFFF.
const QUOTIENTS: [&str; 2] = [
    "1fffe 1fe00 1fc06 1fa10 1f81e 1f62f 1f444 1f25d
     1f07a 1ee9b 1ecbe 1eae7 1e911 1e741 1e572 1e3a7
     1e1e0 1e01c 1de5b 1dc9f 1dae4 1d92e 1d779 1d5c9
     1d41b 1d271 1d0c9 1cf26 1cd83 1cbe5 1ca49 1c8b1
     1c71a 1c587 1c3f7 1c269 1c0de 1bf57 1bdd1 1bc4e
     1bace 1b951 1b7d5 1b65c 1b4e6 1b373 1b201 1b093
     1af26 1adbc 1ac55 1aaf1 1a98d 1a82c 1a6ce 1a573
     1a418 1a2c1 1a16b 1a018 19ec7 19d79 19c2b 19ae1
     19998 19851 1970c 195ca 19489 1934b 1920e 190d4
     18f9a 18e63 18d2e 18bfb 18aca 1899a 1886c 18741
     18616 184ef 183c7 182a3 1817f 1805e 17f3f 17e21
     17d05 17bea 17ad1 179ba 178a4 1778f 1767d 1756c
     1745c 1734f 17241 17137 1702d 16f26 16e1e 16d1a
     16c16 16b14 16a13 16914 16816 1671a 1661e 16525
     1642c 16335 1623f 1614b 16057 15f66 15e75 15d85
     15c97 15bab 15abf 159d5 158ec 15804 1571e 15638
     15554 15471 1538f 152b0 151cf 150f2 15014 14f39
     14e5d 14d83 14caa 14bd3 14afc 14a27 14953 14880
     147ad 146dd 1460c 1453d 1446e 143a1 142d5 1420a
     14140 14077 13faf 13ee9 13e22 13d5d 13c98 13bd5
     13b13 13a51 13991 138d2 13813 13755 13698 135dc
     13521 13466 133ad 132f5 1323d 13186 130d1 1301c
     12f67 12eb4 12e01 12d50 12c9f 12bef 12b3f 12a91
     129e3 12937 1288a 127df 12734 1268b 125e1 12539
     12491 123ea 12344 122a0 121fa 12157 120b3 12011
     11f6f 11ecf 11e2e 11d8e 11cef 11c51 11bb4 11b17
     11a7a 119df 11944 118aa 11811 11778 116df 11648
     115b1 1151b 11485 113f0 1135b 112c8 11235 111a2
     11110 1107f 10fee 10f5e 10ece 10e3f 10db1 10d24
     10c96 10c09 10b7d 10af2 10a67 109dd 10953 108ca
     10841 107b9 10731 106ab 10624 1059e 10518 10494
     1040f 1038b 10308 10286 10203 10181 10100 10080 ffff",
    "b45b b3a7 b2f6 b245 b196 b0e8 b03c af90
     aee7 ae3e ad96 acf1 ac4c aba8 ab06 aa64
     a9c4 a925 a887 a7eb a74f a6b5 a61c a583
     a4ed a456 a3c2 a32e a29b a209 a178 a0e9
     a05a 9fcc 9f3f 9eb3 9e29 9d9e 9d15 9c8e
     9c06 9b80 9afb 9a76 99f2 9970 98ee 986d
     97ed 976d 96ef 9671 95f4 9579 94fd 9483
     9409 9390 9318 92a1 922a 91b4 9140 90ca
     9057 8fe5 8f72 8f00 8e8f 8e1f 8db0 8d41
     8cd3 8c66 8bf9 8b8d 8b22 8ab7 8a4d 89e3
     897a 8912 88aa 8843 87dc 8777 8712 86ad
     8649 85e5 8582 8520 84be 845d 83fc 839c
     833c 82dd 827f 8221 81c3 8167 810a 80af
     8053 7ff8 7f9e 7f44 7eea 7e92 7e39 7de2
     7d8a 7d33 7cdc 7c87 7c30 7bdc 7b87 7b33
     7adf 7a8b 7a39 79e6 7994 7942 78f2 78a1
     7850 7801 77b1 7762 7713 76c5 7677 762a
     75dd 7590 7544 74f8 74ad 7461 7416 73cc
     7382 7338 72ef 72a6 725d 7215 71ce 7186
     713f 70f8 70b1 706b 7026 6fe0 6f9b 6f56
     6f12 6ece 6e8a 6e46 6e04 6dc1 6d7e 6d3c
     6cfa 6cb9 6c77 6c36 6bf6 6bb5 6b75 6b35
     6af6 6ab7 6a78 6a39 69fb 69bd 697f 6942
     6905 68c8 688b 684f 6813 67d7 679b 6760
     6725 66ea 66b0 6676 663c 6602 65c9 658f
     6557 651e 64e6 64ad 6475 643d 6406 63cf
     6398 6361 632a 62f4 62be 6288 6252 621d
     61e8 61b3 617e 614a 6115 60e2 60ae 607a
     6047 6013 5fe1 5fae 5f7b 5f49 5f17 5ee5
     5eb3 5e81 5e50 5e1f 5dee 5dbe 5d8d 5d5c
     5d2c 5cfc 5ccd 5c9d 5c6e 5c3f 5c10 5be1
     5bb2 5b84 5b55 5b27 5afa 5acc 5a9e 5a71 5a5a",
];

#[test]
fn both_console_projection_sweeps_match_mac0_sz_ir_and_flag() {
    let mut g = Gte::default();
    g.write_control(27, 1); // MAC0 = DQB + DQA * quotient = quotient
    for ((h, first), measured) in [(0xffff, 0x8000), (0x5a5a, 0x803f)]
        .into_iter()
        .zip(QUOTIENTS)
    {
        g.write_control(26, h);
        assert_eq!(measured.split_ascii_whitespace().count(), 257);
        for (i, q) in measured.split_ascii_whitespace().enumerate() {
            let z = (first + 0x80 * i as u32).min(65535);
            let expected = u32::from_str_radix(q, 16).unwrap();
            g.write_control(7, z); // TRZ alone sets SZ3, without sign-truncating the input
            assert!(g.command(0x18_0001));
            assert_eq!(g.read_data(24), expected, "GDV H={h:04x} Z={z:04x}");
            assert_eq!(g.read_data(8), expected >> 12);
            assert_eq!(g.read_data(19), z);
            assert_eq!(g.read_control(31), 0x40_0000, "IR3, not divide overflow");
        }
    }
}
