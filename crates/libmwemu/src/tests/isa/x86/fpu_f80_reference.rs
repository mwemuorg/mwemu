//! x87 results checked against values computed with exact rational arithmetic
//! and 600-bit mpmath. Each row is (operation, control word, a, b, expected).

use crate::fpu::FPU;
use crate::fpu::f80::F80;

const PRECISION_EXTENDED: u16 = 0x0300;
const INDEFINITE: u128 = 0xffff_c000_0000_0000_0000;
const PI: u128 = 0x4000_c90f_daa2_2168_c235;

#[rustfmt::skip]
const VECTORS: &[(&str, u16, u128, u128, u128)] = &[
    ("2xm1", 0x037f, 0x3140ec791f3201730ac5, 0x00000000000000000000, 0x3140a3e922a543be4fda),
    ("2xm1", 0x037f, 0x0926800000cc00000000, 0x00000000000000000000, 0x0925b17219129fa5aca2),
    ("2xm1", 0x037f, 0x3fd2c89806b7d68dff0c, 0x00000000000000000000, 0x3fd28b0a831ff0e7c41d),
    ("2xm1", 0x037f, 0x8310cc45c8d2163cf9ef, 0x00000000000000000000, 0x83108d974a0cb2b8391f),
    ("2xm1", 0x077f, 0xbfda9eb0ce393336dc5e, 0x00000000000000000000, 0xbfd9dbfdf059c3296ad6),
    ("2xm1", 0x077f, 0xbfecaf4d06f6531a7c20, 0x00000000000000000000, 0xbfebf304b6a2ef37487c),
    ("2xm1", 0x077f, 0xbfe1f1946c3aab1d8830, 0x00000000000000000000, 0xbfe1a77349893e3ccf05),
    ("2xm1", 0x0b7f, 0x3ffe8000000000000000, 0x00000000000000000000, 0x3ffdd413cccfe7799212),
    ("2xm1", 0x077f, 0x3ffb9a146248ffd2c939, 0x00000000000000000000, 0x3ffadb4469e75a5422d8),
    ("2xm1", 0x0b7f, 0x4006ca75131d067f0351, 0x00000000000000000000, 0x40c9afbe311a13549507),
    ("2xm1", 0x0f7f, 0x99bc8000000000000000, 0x00000000000000000000, 0x99bbb17217f7d1cf79ab),
    ("2xm1", 0x0f7f, 0x3febfffffffffffb7fb7, 0x00000000000000000000, 0x3febb1721fa7c18511bb),
    ("2xm1", 0x0f7f, 0x22c48000000001305340, 0x00000000000000000000, 0x22c3b17217f7d3755c0d),
    ("2xm1", 0x0f7f, 0x3fe48000000000000010, 0x00000000000000000000, 0x3fe3b17217ff81bef9db),
    ("atan", 0x037f, 0xbfffffffffffffffff26, 0x3ffeffffffffffffffea, 0xbfff8db70c975df2233c),
    ("atan", 0x0f7f, 0x402fa9bc92415ee4673b, 0xc0038000000040000000, 0x3fffc90fdaa2216eca9f),
    ("atan", 0x037f, 0x86c5853501297de1bd80, 0x755cffffffffffffb080, 0x80000000000000000000),
    ("atan", 0x0b7f, 0x40329c45c5f4c9220265, 0x4036dd4f983b0de44c20, 0x3ffab4a66a69694976d1),
    ("atan", 0x037f, 0xc024ffffffffffffffae, 0x400cb822c99dcd4c211a, 0xbfffc90fda461003f34e),
    ("atan", 0x037f, 0xbffbb6615afa5aaa4ff8, 0x3fd38000000000000000, 0xbfffc90fdaa2210eeca2),
    ("atan", 0x0f7f, 0xd57b8a4999eb9e1aca94, 0x188ea71d4dac34369f2a, 0xbfffc90fdaa22168c234),
    ("atan", 0x077f, 0x44f78000000230000000, 0x0a4cc4d709dbe2cae47c, 0x3fffc90fdaa22168c234),
    ("atan", 0x0b7f, 0x4271f155f7893f768d3b, 0x99078000170000000000, 0x3fffc90fdaa22168c235),
    ("atan", 0x0f7f, 0xefa3ffffffffffffffff, 0x52678000002600000000, 0xbfffc90fdaa22168c234),
    ("atan", 0x077f, 0xbffc8efb54d51b345a27, 0xbffce598cd2b926ce3e4, 0xc000a56a486b3be7d193),
    ("atan", 0x0b7f, 0x3fdadb648d8eee516002, 0x3fe6cc0833abea6e91b0, 0x3ff389a2f82510cbbff5),
    ("atan", 0x0b7f, 0xbffe8c0cbf64d6622b84, 0x4000fffffffffffffa38, 0xbffc8b2fad865bf0c7e6),
    ("atan", 0x077f, 0xc032ffffffffffff9d92, 0xc0008000000000000000, 0xbfffc90fdaa22168d235),
    ("cos", 0x037f, 0x4000c90fdaa22168c235, 0x00000000000000000000, 0xbfff8000000000000000),
    ("cos", 0x037f, 0x4000c90fdaa22168c234, 0x00000000000000000000, 0xbfff8000000000000000),
    ("cos", 0x037f, 0x3fffc90fdaa22168c235, 0x00000000000000000000, 0xbfbe8000000000000000),
    ("cos", 0x037f, 0xbffffffffffffffffeda, 0x00000000000000000000, 0xbffdd51132ba9b9020f4),
    ("cos", 0x077f, 0xbffe88e8a4e20a28e179, 0x00000000000000000000, 0x3ffedc414034303645a2),
    ("cos", 0x0f7f, 0xc01a8000319400000000, 0x00000000000000000000, 0x3ffec3c9149b9860df62),
    ("cos", 0x0f7f, 0x40308036048000000000, 0x00000000000000000000, 0x3ffeff722b55aa445b52),
    ("cos", 0x0f7f, 0x3fffa59058b49a2bc99b, 0x00000000000000000000, 0x3ffd8c2ddd5077845213),
    ("cos", 0x077f, 0xbfdec0a6b13ddeb6a4ef, 0x00000000000000000000, 0x3ffeffffffffffffffff),
    ("cos", 0x077f, 0xbffdffffffffffffbe4e, 0x00000000000000000000, 0x3ffee0a94032dbea8cad),
    ("cos", 0x0f7f, 0xbffec67e15658baa6aa2, 0x00000000000000000000, 0x3ffeb6d3b8d830a1c4e3),
    ("cos", 0x077f, 0x3fb9f9fc69091a400d73, 0x00000000000000000000, 0x3ffeffffffffffffffff),
    ("cos", 0x0b7f, 0xbfd1fb8056e61cbee8d1, 0x00000000000000000000, 0x3fff8000000000000000),
    ("cos", 0x0b7f, 0xbffefffffffffffffffe, 0x00000000000000000000, 0x3ffe8a51407da8345c94),
    ("div", 0x027f, 0x4470e0215d67f468ea91, 0x3a8de88eaad5d81119ff, 0x49e1f6b93b9a41012800),
    ("div", 0x037f, 0x8045ae7209c64afd1877, 0x80238000000000007400, 0x4021ae7209c64afc7a60),
    ("div", 0x027f, 0xffbabe354269c7e1d414, 0xfff68000000000000000, 0x3fc3be354269c7e1d800),
    ("div", 0x0f7f, 0xc013c74503972ba3011f, 0x4011e348b969af1f6d3c, 0xc000e0723065ed876b04),
    ("div", 0x0e7f, 0xc00a81b0ba21c51f859c, 0x400eba3abc930584a8e3, 0xbffab24753793eb25000),
    ("div", 0x077f, 0xffc891b1ff2ef01b6e3d, 0xffacf77b29ecd93f6868, 0x401a96b5e20f4ba484cc),
    ("div", 0x007f, 0x5cc2bdda906125ecee37, 0xbe4dfffffffffffffc45, 0xde73bdda900000000000),
    ("div", 0x0b7f, 0xbfdac76537b5383c66e2, 0xbfe5afd489fa193d2d02, 0x3ff49127a389bd75829f),
    ("div", 0x077f, 0xc018800000008d040000, 0x401fd5c373b55baf8cbd, 0xbff7994a796034777aae),
    ("div", 0x0b7f, 0x00000000bd8266a03cdb, 0xb341fffffffffffffffe, 0x8caebd8266a03cdb0001),
    ("div", 0x007f, 0x7fdfed3592c4e2812594, 0x7fe38000000064000000, 0x3ffbed35930000000000),
    ("div", 0x0f7f, 0x8041fffffffffffb28e3, 0x803e8000000000004000, 0x4002fffffffffffaa8e3),
    ("div", 0x0e7f, 0xc0078000000000000000, 0x4014e59114fc37cc7c4b, 0xbff18ebd0b6db29bd000),
    ("div", 0x007f, 0x2a9dffffffffffffffdf, 0xb9c9fad7b4339881c4ce, 0xb0d382a1b90000000000),
    ("f32", 0x037f, 0x3f7ba62718f23acf5e01, 0x00000000000000000000, 0x0000000000000002989c),
    ("f32", 0x077f, 0xc04b8000000000000000, 0x00000000000000000000, 0x000000000000e5800000),
    ("f32", 0x037f, 0xbbe5bef724258990e601, 0x00000000000000000000, 0x00000000000080000000),
    ("f32", 0x0b7f, 0x3f78d7918f7cfde954e0, 0x00000000000000000000, 0x00000000000000006bc9),
    ("f32", 0x077f, 0x3bf98886cff5847ad4fe, 0x00000000000000000000, 0x00000000000000000000),
    ("f32", 0x0b7f, 0xc3fbf6879d9861b0dab4, 0x00000000000000000000, 0x000000000000ff7fffff),
    ("f32", 0x0f7f, 0x40538000000000000000, 0x00000000000000000000, 0x00000000000069800000),
    ("f32", 0x037f, 0xbfbefffffffffff9186a, 0x00000000000000000000, 0x0000000000009f800000),
    ("f32", 0x037f, 0xc400ffffffffffffff80, 0x00000000000000000000, 0x000000000000ff800000),
    ("f32", 0x077f, 0x3f6ae82bb1361c56d8ad, 0x00000000000000000000, 0x00000000000000000001),
    ("f32", 0x077f, 0x40118be8ab0748059592, 0x00000000000000000000, 0x000000000000488be8ab),
    ("f32", 0x0f7f, 0x3fdd813d83fb45009031, 0x00000000000000000000, 0x0000000000002e813d83),
    ("f32", 0x0b7f, 0x3be18000000000000800, 0x00000000000000000000, 0x00000000000000000001),
    ("f32", 0x0f7f, 0x3ff4fffffffffffff6cb, 0x00000000000000000000, 0x0000000000003a7fffff),
    ("f64", 0x037f, 0xbff88000000000035788, 0x00000000000000000000, 0x0000bf8000000000006b),
    ("f64", 0x037f, 0x3f728000000000000000, 0x00000000000000000000, 0x00003720000000000000),
    ("f64", 0x0f7f, 0xbff08000000000000a56, 0x00000000000000000000, 0x0000bf00000000000001),
    ("f64", 0x037f, 0xc3ffba48d28eaf910ad7, 0x00000000000000000000, 0x0000fff0000000000000),
    ("f64", 0x0b7f, 0xc01dbfe93f82fbbff627, 0x00000000000000000000, 0x0000c1d7fd27f05f77fe),
    ("f64", 0x037f, 0x43ffce5f03bac3ffcfb5, 0x00000000000000000000, 0x00007ff0000000000000),
    ("f64", 0x0f7f, 0xc3fdffffffffffffffbd, 0x00000000000000000000, 0x0000ffdfffffffffffff),
    ("f64", 0x0f7f, 0x3befffffffffffffffeb, 0x00000000000000000000, 0x000000000007ffffffff),
    ("f64", 0x0b7f, 0x41c3fffffffffffffb71, 0x00000000000000000000, 0x00005c40000000000000),
    ("f64", 0x0f7f, 0x401e86e5e76617657a87, 0x00000000000000000000, 0x000041e0dcbcecc2ecaf),
    ("f64", 0x0b7f, 0xc1dc800e9de0c0c4e5db, 0x00000000000000000000, 0x0000ddc001d3bc18189c),
    ("f64", 0x0b7f, 0x3f8af2a43548f3799041, 0x00000000000000000000, 0x000038ae5486a91e6f33),
    ("f64", 0x077f, 0xbf80ad08dba0d5024cd5, 0x00000000000000000000, 0x0000b805a11b741aa04a),
    ("f64", 0x077f, 0x3fe0822ac0a57beeec4b, 0x00000000000000000000, 0x00003e00455814af7ddd),
    ("mul", 0x037f, 0x8037cc01879e6e459abd, 0x8025f3797071288c7267, 0x00000000000000000000),
    ("mul", 0x027f, 0x4000ffffffffffffbf31, 0x3ff2fffffffffffff3c2, 0x3ff4ffffffffffffb000),
    ("mul", 0x027f, 0xbac4d63c22ae225e2b74, 0x30c0b43132f4c7cf86a7, 0xab8696cb7489aacc4800),
    ("mul", 0x047f, 0x0000000000000000005a, 0xc9648000000000030000, 0x892db400010000000000),
    ("mul", 0x0b7f, 0x7fcfdf6ef500d956b4fe, 0xffb48000000000000000, 0xfffeffffffffffffffff),
    ("mul", 0x037f, 0xb191f2b2128305d5afc2, 0xd96c8000000000004000, 0x4afef2b2128305d6291b),
    ("mul", 0x027f, 0x0009b6728647dcf17a11, 0x000fd959fba77dc0c957, 0x00000000000000000000),
    ("mul", 0x037f, 0x2d72b31b8eeebe988057, 0xc2d4b416435caf136bc5, 0xb047fbfde7fe6aa9c45c),
    ("mul", 0x047f, 0x0000000000000000002b, 0xc10f8000000037800000, 0x80d7ac00010000000000),
    ("mul", 0x007f, 0x00258000000000000034, 0x8007c378886fcc8d0a66, 0x80000000000000000000),
    ("mul", 0x0b7f, 0xc010ab78348f8e544d56, 0xbfed8000001300000000, 0x3ffeab7834a9022c1aa6),
    ("mul", 0x007f, 0xbff4a936450f98beb42e, 0x3fff80000000000c7400, 0xbff4a936450000000000),
    ("mul", 0x007f, 0x5cc2bdda906125ecee37, 0xbe4dfffffffffffffc45, 0xdb11bdda900000000000),
    ("mul", 0x007f, 0x001ba396f52e1ab78a6d, 0x8051f41eccd7294d80e2, 0x80000000000000000000),
    ("prem", 0x037f, 0xbfe7da068b4a0dbec56d, 0x400af3d0539ac1a75e66, 0xbfe7da068b4a0dbec56d),
    ("prem", 0x037f, 0x400ffcaff9429b04c190, 0xbffaf98e1b338243a293, 0x3ff9d8f483f822bc22d4),
    ("prem", 0x037f, 0xbfe5ec2af3075d781a9b, 0xc02f9464c77fb9707684, 0xbfe5ec2af3075d781a9b),
    ("prem", 0x037f, 0xbfebae86d34bc10efa08, 0xc01de852d3a4b41bba6b, 0xbfebae86d34bc10efa08),
    ("prem1", 0x037f, 0xbffa8000006500000000, 0x402bffffffffffffffff, 0xbffa8000006500000000),
    ("prem1", 0x037f, 0x3fc3be0b3d552d4a4982, 0xc01083cc41661ac57b40, 0x3fc3be0b3d552d4a4982),
    ("prem1", 0x037f, 0x3fecf6be66ff5e78487b, 0xbfcbffffffffffffff97, 0xbfca861edc7f2f9f04d2),
    ("prem1", 0x037f, 0x4004a8ea876d4d056c80, 0xbff1c6469701993844cc, 0x3fefb92dc4b15e3cc260),
    ("rndint", 0x037f, 0xc01ba24a5d6b1e7db9b2, 0x00000000000000000000, 0xc01ba24a5d6800000000),
    ("rndint", 0x0b7f, 0x3ff1d9685226bde2cd27, 0x00000000000000000000, 0x3fff8000000000000000),
    ("rndint", 0x037f, 0x402a9d10ed6fbcd198b3, 0x00000000000000000000, 0x402a9d10ed6fbcd00000),
    ("rndint", 0x077f, 0xbff0b92437a189e32e7e, 0x00000000000000000000, 0xbfff8000000000000000),
    ("rndint", 0x0b7f, 0x400f8017a94000000000, 0x00000000000000000000, 0x400f8018000000000000),
    ("rndint", 0x037f, 0x3fd5a2954dc73d6b1871, 0x00000000000000000000, 0x00000000000000000000),
    ("rndint", 0x077f, 0xc02e8000000000001417, 0x00000000000000000000, 0xc02e8000000000010000),
    ("rndint", 0x0b7f, 0xc009bbbdc9ca52c5ce9f, 0x00000000000000000000, 0xc009bba0000000000000),
    ("rndint", 0x0b7f, 0x3febbfedb42451e81157, 0x00000000000000000000, 0x3fff8000000000000000),
    ("rndint", 0x0f7f, 0x403fb2fd0e1dfbfcad37, 0x00000000000000000000, 0x403fb2fd0e1dfbfcad37),
    ("rndint", 0x0f7f, 0xc011b80d8e3b9255d4e9, 0x00000000000000000000, 0xc011b80d800000000000),
    ("rndint", 0x077f, 0xbff8b2d2511add1fd34e, 0x00000000000000000000, 0xbfff8000000000000000),
    ("rndint", 0x037f, 0x3ff5b90eaa79d9b839d6, 0x00000000000000000000, 0x00000000000000000000),
    ("rndint", 0x0f7f, 0xbfb9fffffffffffff499, 0x00000000000000000000, 0x80000000000000000000),
    ("scale", 0x037f, 0xbfbee4424144bcbb8a82, 0x400c83d9280000000000, 0xe0b4e4424144bcbb8a82),
    ("scale", 0x077f, 0x402eed54fb1917dde0b4, 0x400ca7b0f80000000000, 0x6a1aed54fb1917dde0b4),
    ("scale", 0x077f, 0xbfdc8fa9d483263a2a38, 0x4004a1b4000000000000, 0xc0048fa9d483263a2a38),
    ("scale", 0x0b7f, 0x400a800000005e800000, 0x4004db24000000000000, 0x4040800000005e800000),
    ("scale", 0x0b7f, 0x3fe68bc7c49ad18cb08c, 0xc0018240000000000000, 0x3fe28bc7c49ad18cb08c),
    ("scale", 0x077f, 0x400391afe68b440a32e0, 0x4000d000000000000000, 0x400691afe68b440a32e0),
    ("scale", 0x077f, 0xc04588339ead86d83350, 0xc00cc24a140000000000, 0x8fb388339ead86d83350),
    ("scale", 0x0f7f, 0x402dffffffffffffc75f, 0x400cb278cc0000000000, 0x6ccbffffffffffffc75f),
    ("scale", 0x0f7f, 0x3fbbcdd911623c3ac27c, 0xc00aa1fd900000000000, 0x359ccdd911623c3ac27c),
    ("scale", 0x0b7f, 0xc00c8000000000000000, 0x4004af18000000000000, 0xc0378000000000000000),
    ("scale", 0x0f7f, 0xbfcbe7aec321a2f3237c, 0xc00a932b500000000000, 0xb699e7aec321a2f3237c),
    ("scale", 0x0f7f, 0x400ffcaff9429b04c190, 0xc00a9ece100000000000, 0x3623fcaff9429b04c190),
    ("scale", 0x037f, 0x3fd5ba7cb89e806f3ec1, 0x400b89acc00000000000, 0x510aba7cb89e806f3ec1),
    ("scale", 0x037f, 0xc03b8000000000000000, 0xc00d8291760000000000, 0x80000000000000000000),
    ("sin", 0x037f, 0x4000c90fdaa22168c235, 0x00000000000000000000, 0xbfbf8000000000000000),
    ("sin", 0x037f, 0x4000c90fdaa22168c234, 0x00000000000000000000, 0x3fc0c000000000000000),
    ("sin", 0x037f, 0x3fffc90fdaa22168c235, 0x00000000000000000000, 0x3fff8000000000000000),
    ("sin", 0x037f, 0xbfd380000000001ba300, 0x00000000000000000000, 0xbfd380000000001ba300),
    ("sin", 0x0f7f, 0xbfc0ffffffffffffe096, 0x00000000000000000000, 0xbfc0ffffffffffffe095),
    ("sin", 0x077f, 0xc001aa399f763cf16b50, 0x00000000000000000000, 0x3ffed23f6ae38df29c84),
    ("sin", 0x0f7f, 0x3fc4e7911a9f4095d35f, 0x00000000000000000000, 0x3fc4e7911a9f4095d35e),
    ("sin", 0x0b7f, 0xbfdaf851a5cea5ba40e3, 0x00000000000000000000, 0xbfdaf851a5cea5ba40e2),
    ("sin", 0x0b7f, 0x400bf5bba9eefc056272, 0x00000000000000000000, 0xbffad31c361de75b164c),
    ("sin", 0x0f7f, 0x40008c3e5ffa8d403754, 0x00000000000000000000, 0x3ffed046e226efe38d95),
    ("sin", 0x0f7f, 0xc014fffffffffff89888, 0x00000000000000000000, 0xbffef9a214139ddfb096),
    ("sin", 0x0b7f, 0xc001801ae9cc00000000, 0x00000000000000000000, 0x3ffec24a461f0da9160f),
    ("sin", 0x0b7f, 0xbfd1fb8056e61cbee8d1, 0x00000000000000000000, 0xbfd1fb8056e61cbee8d0),
    ("sin", 0x077f, 0xbfdec0a6b13ddeb6a4ef, 0x00000000000000000000, 0xbfdec0a6b13ddeb6a4ef),
    ("sqrt", 0x0f7f, 0x3ffc986f991e4d16a1b6, 0x00000000000000000000, 0x3ffdc58b3df977058d8e),
    ("sqrt", 0x047f, 0x00298000000000bb3680, 0x00000000000000000000, 0x20148000000000000000),
    ("sqrt", 0x0e7f, 0x401ff9e881daef2f66ae, 0x00000000000000000000, 0x400fb2da4431ccaa2800),
    ("sqrt", 0x0b7f, 0x000f800306a400000000, 0x00000000000000000000, 0x20078001834fb605e6d9),
    ("sqrt", 0x0e7f, 0x401ba355017c9f754ad6, 0x00000000000000000000, 0x400d90973f73e83cd000),
    ("sqrt", 0x0b7f, 0x6994f19511299cf49ba9, 0x00000000000000000000, 0x54c9f8afca8df70468d1),
    ("sqrt", 0x007f, 0x400d8fbbcc7a06748480, 0x00000000000000000000, 0x400687a38c0000000000),
    ("sqrt", 0x007f, 0x5043920e14817761525d, 0x00000000000000000000, 0x482188bad50000000000),
    ("sqrt", 0x037f, 0x0037e23788a7a470fe90, 0x00000000000000000000, 0x201baa29f80ddff0d9f9),
    ("sqrt", 0x077f, 0x376fdc92952fc3fd9664, 0x00000000000000000000, 0x3bb7a807141cc84289ed),
    ("sqrt", 0x037f, 0x0016e7aab2f19a85da63, 0x00000000000000000000, 0x200af387984ba7930fc4),
    ("sqrt", 0x047f, 0x0006fffffffffffffffe, 0x00000000000000000000, 0x2002ffffff0000000000),
    ("sqrt", 0x0f7f, 0x74808000000000009e00, 0x00000000000000000000, 0x5a3fb504f333f9ded43d),
    ("sqrt", 0x0f7f, 0x409ba37815cd9e6de200, 0x00000000000000000000, 0x404d90a6c59000000000),
    ("sum", 0x0b7f, 0x7fddfffffffffffffc94, 0xffcd8000013000000000, 0x7fddffff7ffffecffc94),
    ("sum", 0x047f, 0x801181cf0e30427a8e6d, 0x0018eceb0cf15f7214bb, 0x0018ebe76e0000000000),
    ("sum", 0x027f, 0x0052e1190b6a07865409, 0x8007fffffffffffffff9, 0x0052e1190b6a07865800),
    ("sum", 0x077f, 0x3fe08000000000000000, 0xbff58000000000000000, 0xbff4fffff80000000000),
    ("sum", 0x047f, 0x800000016cdd0e7ddbb6, 0x8042ae92d332929b8b3d, 0x8042ae92d40000000000),
    ("sum", 0x0f7f, 0x463b837877d5853f7307, 0x4632fffffffffffffffa, 0x463b83f877d5853f7306),
    ("sum", 0x047f, 0xffe78000000000000000, 0x7fc3fc6e2c5d0d376f99, 0xffe78000000000000000),
    ("sum", 0x0f7f, 0x8014abceabfc797aaf3f, 0x00408904bde5e5be9fbd, 0x00408904bde5e5b3e2d2),
    ("sum", 0x047f, 0xc009beba2db9e42eebc1, 0xc014ffffffffffffffff, 0xc015800bec0000000000),
    ("sum", 0x0e7f, 0x523bffffffffffff32bf, 0x5865afa7a7e46b1cae74, 0x5865afa7a7e46b1ca800),
    ("sum", 0x027f, 0x7fcd9167ebb4f239b39e, 0x7fe9f22ad62d45f8ab97, 0x7fe9f22ad6365c776800),
    ("sum", 0x027f, 0xffacffffffffffffda8e, 0x7fc0c24abc5d616d6fcf, 0x7fc0c24aac5d616d7000),
    ("sum", 0x037f, 0xbfdade4ff87fdc51bc90, 0x3ffabd5b822b8157f61e, 0x3ffabd5b822aa307fd9e),
    ("sum", 0x007f, 0x3fdc8000000000000000, 0x401c9422a7ce6d6d6fc4, 0x401c9422a80000000000),
    ("tan", 0x037f, 0x4000c90fdaa22168c235, 0x00000000000000000000, 0x3fbf8000000000000000),
    ("tan", 0x037f, 0x4000c90fdaa22168c234, 0x00000000000000000000, 0xbfc0c000000000000000),
    ("tan", 0x037f, 0x3fffc90fdaa22168c235, 0x00000000000000000000, 0xc0408000000000000000),
    ("tan", 0x037f, 0xbfd3a3d79cf66bf1011e, 0x00000000000000000000, 0xbfd3a3d79cf66bf1011e),
    ("tan", 0x0f7f, 0x3fc8a6d222e0f593468d, 0x00000000000000000000, 0x3fc8a6d222e0f593468d),
    ("tan", 0x0f7f, 0x4002917efdcb367e9156, 0x00000000000000000000, 0xbffdb01a1baf026b641a),
    ("tan", 0x077f, 0xbfe0bde622607d2fc13e, 0x00000000000000000000, 0xbfe0bde622607d2fc141),
    ("tan", 0x0f7f, 0x3ff28000000000078b20, 0x00000000000000000000, 0x3ff28000000aaab236db),
    ("tan", 0x0b7f, 0xc0068000000000000000, 0x00000000000000000000, 0x3fff8532de6737a45e04),
    ("tan", 0x0f7f, 0x4035dfa8e7e111258fdb, 0x00000000000000000000, 0xbffee9b9f293823ccc7d),
    ("tan", 0x0b7f, 0xc0008000000000000000, 0x00000000000000000000, 0x40008bd7b1704a87c1db),
    ("tan", 0x077f, 0x3ffd8001605600000000, 0x00000000000000000000, 0x3ffd82bda471019217fe),
    ("tan", 0x0b7f, 0xc016ffffffffffffffff, 0x00000000000000000000, 0x3fff9f514138d61dde04),
    ("tan", 0x077f, 0xbffd96c1f57e5f9bbed0, 0x00000000000000000000, 0xbffd9b45694af9515a4b),
    ("yl2x", 0x037f, 0x400dc3c8ce9a0a86bfde, 0x1a5cccd1f70d8e6bfbea, 0xc01ae6414f7969b7eef4),
    ("yl2x", 0x037f, 0x3ffba67538a4d43efd46, 0x3fff8000d98f00000000, 0x3feccc15945554ddcb02),
    ("yl2x", 0x037f, 0x4015f1d8185718013330, 0x7cb88000001598000000, 0x4023e575ab78032df532),
    ("yl2x", 0x037f, 0x40078000000000000000, 0x2e5d8000000000000000, 0xc0138d10000000000000),
    ("yl2x", 0x0b7f, 0xbffd8000006800000000, 0x3fff8000000000107b30, 0xbfd2be38026968fd3617),
    ("yl2x", 0x0f7f, 0x400289535b116f9e3357, 0x3fffdf45c8bd55a7e888, 0x4001dc73c31ac03148ff),
    ("yl2x", 0x0b7f, 0xc00e8000000000000000, 0x3ffefffffffffe472600, 0x3fe79f00eb52bc49b191),
    ("yl2x", 0x0f7f, 0xbfedf18d205acd9e228c, 0x3ffe9d64dc785cee2cbd, 0x3feda98307a72222cccc),
    ("yl2x", 0x0b7f, 0xc01b8000000000000000, 0x3fff80000000272ee000, 0xbff9e21df976ef371c38),
    ("yl2x", 0x0f7f, 0x3ff28025368000000000, 0x3ffef859715addec2361, 0xbfedb37f0e1a667de041),
    ("yl2x", 0x0f7f, 0xc004ffffffffffffffff, 0x3fffd98937a4e5ea94e1, 0xc004c3de466569f918c6),
    ("yl2x", 0x0b7f, 0x3fea9e5f6f2508e5d781, 0x3fff800000a218000000, 0x3fd390abc4b25158fbcc),
    ("yl2x", 0x077f, 0xc00c882017077bc2ec65, 0x70ee9065166f4cf82b81, 0xc019d0298f911de02247),
    ("yl2x", 0x077f, 0xc0118000000000000000, 0x4873d2cf0f98eaf1a6b6, 0xc01c874b84441749fb72),
    ("yl2xp1", 0x037f, 0xbff4ffffffffffffa4ef, 0xbfc28279a56883d0c97b, 0x3fb8bc3c63a4275fee58),
    ("yl2xp1", 0x037f, 0x3ffedad1dc50f3c8b096, 0x3fe4800002e550000000, 0x3fe49dd85bd080a5485f),
    ("yl2xp1", 0x037f, 0x40138000000000000000, 0xbfcdfbb9334e15488ea3, 0xbfe2b59480088b30c48a),
    ("yl2xp1", 0x037f, 0x3ffa8000000000000000, 0xb638bced50a626541b54, 0xb63488483338317110e7),
    ("yl2xp1", 0x0b7f, 0x3feee9eacc0917cd415f, 0xbffe8cc50b840bd93c3f, 0xbfef86b139ed6b915228),
    ("yl2xp1", 0x0b7f, 0xbff280001f4bc0000000, 0x3fff9a062e392a073b8d, 0xbff291e101514952b82e),
    ("yl2xp1", 0x0b7f, 0xc006fffffffffffffe69, 0xbffd8000076803000000, 0x4005d47fd9cb304bde1d),
    ("yl2xp1", 0x0b7f, 0xc002b6f7ab1551b215e2, 0x4001eae8d30681271c6e, 0xc0048bfac43894644054),
    ("yl2xp1", 0x077f, 0x3ff3b07bf2f4663cdcac, 0x9934fffffffffffffe2c, 0x9929fe9ce3702839d675),
    ("yl2xp1", 0x077f, 0xbff48899a69c8ce8a57c, 0x93e680070f0000000000, 0x13dbc51d68d10af04f89),
    ("yl2xp1", 0x0f7f, 0xbffad9213969eac08b0c, 0x3fd7fffffffffffffffd, 0xbfd49ca04381fd1d8165),
    ("yl2xp1", 0x077f, 0xc01480000000000000c0, 0x2c32ffffffffffffffd7, 0xac48b8aa3b295c17f1b4),
    ("yl2xp1", 0x077f, 0x40008000000000080000, 0xbfd1c5201bd7a9a964a5, 0xbfd38e3228e3beac26d7),
    ("yl2xp1", 0x0f7f, 0x3ff4ffffffffffffe586, 0x3fcdba450f8f818c4e5c, 0x3fc4865d80177d1086f3),
];

fn unary(a: u128, control: u16, operation: fn(&mut FPU)) -> FPU {
    let mut fpu = FPU::new();
    fpu.set_ctrl(control);
    fpu.push_f80(F80 { st: a });
    operation(&mut fpu);
    fpu
}

fn binary(a: u128, b: u128, control: u16, operation: fn(&mut FPU)) -> u128 {
    let mut fpu = FPU::new();
    fpu.set_ctrl(control);
    fpu.push_f80(F80 { st: a });
    fpu.push_f80(F80 { st: b });
    operation(&mut fpu);
    fpu.get_st_u80(0)
}

fn evaluate(operation: &str, control: u16, a: u128, b: u128) -> u128 {
    let other = F80 { st: b };
    let mut value = F80 { st: a };
    match operation {
        "mul" => value.multiply(other, control),
        "div" => value.divide(other, control),
        "sum" => value.sum(other, control),
        "sqrt" => value.sqrt(control),
        "rndint" => value.round_to_integer(control),
        "scale" => value.scale(other, control | PRECISION_EXTENDED),
        "prem" => drop(value.remainder(other, false)),
        "prem1" => drop(value.remainder(other, true)),
        "f64" => return value.to_f64_bits(control).into(),
        "f32" => return value.to_f32_bits(control).into(),
        "sin" => return unary(a, control, FPU::fsin).get_st_u80(0),
        "cos" => return unary(a, control, FPU::fcos).get_st_u80(0),
        "tan" => return unary(a, control, FPU::fptan).get_st_u80(1),
        "2xm1" => return unary(a, control, FPU::f2xm1).get_st_u80(0),
        "atan" => return binary(a, b, control, FPU::fpatan),
        "yl2x" => return binary(a, b, control, FPU::fyl2x),
        "yl2xp1" => return binary(a, b, control, FPU::fyl2xp1),
        _ => panic!("unknown operation {operation}"),
    }
    value.get()
}

#[test]
fn x87_results_match_reference_values() {
    for &(operation, control, a, b, expected) in VECTORS {
        let result = evaluate(operation, control, a, b);
        assert_eq!(
            result, expected,
            "{operation} control={control:#06x} a={a:#022x} b={b:#022x}"
        );
    }
}

#[test]
fn fsin_reduces_with_the_66_bit_pi() {
    // The processor reduces with a 66-bit pi, which the extended pi exceeds by
    // 2^-64. The mathematical sine of the extended pi is -5.02e-20.
    let mut fpu = unary(PI, 0x037f, FPU::fsin);
    assert_eq!(fpu.get_st_u80(0), 0xbfbf_8000_0000_0000_0000);
}

#[test]
fn trig_leaves_an_operand_out_of_range() {
    let huge = 0x403e_8000_0000_0000_0000;
    let mut fpu = unary(huge, 0x037f, FPU::fsin);
    assert_eq!(fpu.get_st_u80(0), huge);
    assert!(fpu.get_status_c2(), "C2 reports the unreduced operand");
    let fpu = unary(PI, 0x037f, FPU::fcos);
    assert!(!fpu.get_status_c2());
}

#[test]
fn constants_follow_the_rounding_mode() {
    for (control, expected) in [
        (0x037f, PI),
        (0x077f, PI - 1),
        (0x0b7f, PI),
        (0x0f7f, PI - 1),
        // Precision control does not apply to the constant loads.
        (0x007f, PI),
    ] {
        let mut fpu = FPU::new();
        fpu.set_ctrl(control);
        fpu.fldpi();
        assert_eq!(fpu.get_st_u80(0), expected, "control={control:#06x}");
    }
}

#[test]
fn special_operands() {
    let infinity = 0x7fff_8000_0000_0000_0000;
    let one = 0x3fff_8000_0000_0000_0000;
    let negative_zero = 1 << 79;
    assert_eq!(evaluate("sqrt", 0x037f, one | negative_zero, 0), INDEFINITE);
    assert_eq!(evaluate("sqrt", 0x037f, negative_zero, 0), negative_zero);
    assert_eq!(evaluate("sin", 0x037f, infinity, 0), INDEFINITE);
    assert_eq!(evaluate("mul", 0x037f, infinity, 0), INDEFINITE);
    assert_eq!(evaluate("yl2x", 0x037f, one, 0), infinity | negative_zero);
    assert_eq!(
        evaluate("yl2x", 0x037f, one, one | negative_zero),
        INDEFINITE
    );
    assert_eq!(evaluate("yl2xp1", 0x037f, one, one), one);
    assert_eq!(evaluate("2xm1", 0x037f, one, 0), one);
    assert_eq!(evaluate("atan", 0x037f, 0, one | negative_zero), PI);
    // A signaling NaN is quieted and keeps its payload.
    let signaling = 0x7fff_8000_0000_0000_1234;
    let quiet = signaling | 1 << 62;
    assert_eq!(evaluate("sqrt", 0x037f, signaling, 0), quiet);
    assert_eq!(evaluate("f64", 0x037f, signaling, 0) >> 51, 0xfff);
}

#[test]
fn fxtract_splits_exponent_and_significand() {
    let mut fpu = unary(0x4004_a000_0000_0000_0000, 0x037f, FPU::fxtract);
    assert_eq!(fpu.get_st_u80(0), 0x3fff_a000_0000_0000_0000);
    assert_eq!(fpu.get_st_u80(1), 0x4001_a000_0000_0000_0000);
}

#[test]
fn fbld_reads_packed_decimal() {
    // -123 456 789 012 345 678: nine digit bytes, least significant first, then the sign.
    let packed = [0x78, 0x56, 0x34, 0x12, 0x90, 0x78, 0x56, 0x34, 0x12, 0x80];
    // The integer needs 57 bits, more than a double holds.
    assert_eq!(
        F80::from_packed_decimal(&packed).get(),
        0xc037_db4d_a5d3_1879_a700
    );
    assert_eq!(
        F80::from_packed_decimal(&[0x1a, 0, 0, 0, 0, 0, 0, 0, 0, 0]).get(),
        INDEFINITE
    );
}
