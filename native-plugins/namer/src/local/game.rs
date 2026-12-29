//! 名字竞技场本地面板算法，对齐 name_utils 和 sqrtools 3.3.2。
use std::collections::HashMap;

pub(super) struct Player<'a> {
    pub name: &'a str,
    pub team: &'a str,
    pub base: [u8; 128],
    pub order: [usize; 16],
}

impl<'a> Player<'a> {
    pub fn parse(raw: &'a str) -> Option<Self> {
        let (name, team) = raw.split_once('@').unwrap_or((raw, raw));
        let team = if team.is_empty() { name } else { team };
        if raw.is_empty() || team.contains('@') || name.len() > 255 || team.len() > 255 {
            return None;
        }

        // 队名一轮、名字两轮；每个 UTF-8 字节串前保留一个零字节。
        let mut values: [u8; 256] = std::array::from_fn(|i| i as u8);
        for key in [team, name, name] {
            let mut j = 0;
            for (i, byte) in std::iter::once(0)
                .chain(key.bytes())
                .cycle()
                .take(256)
                .enumerate()
            {
                j = (j + usize::from(byte) + usize::from(values[i])) % 256;
                values.swap(i, j);
            }
        }

        let mut base = [0; 128];
        let selected = values
            .iter()
            .map(|x| x.wrapping_mul(181).wrapping_add(160))
            .filter(|x| (89..217).contains(x));
        for (v, x) in base.iter_mut().zip(selected) {
            *v = x & 63;
        }
        Some(Self {
            name,
            team,
            base,
            order: skill_order(values),
        })
    }

    pub fn skill_groups(&self) -> &[[u8; 4]] {
        self.base[64..].as_chunks::<4>().0
    }

    pub fn stats(&self, before: Option<&Stats>) -> Stats {
        let (attributes, potential) = self.attributes();
        let mut levels = [0u8; 16];
        let mut last_active = None;
        for (slot, group) in self.skill_groups().iter().enumerate() {
            let id = self.order[slot];
            if id >= 35 {
                continue;
            }
            let level = group.iter().min().unwrap().saturating_sub(10);
            levels[slot] = level;
            // 同队加成新激活的技能不能再享受末尾主动翻倍或座位加成。
            if level == 0 || before.is_some_and(|old| old.levels[slot] == 0) {
                continue;
            }
            if id < 25 {
                last_active = Some(slot);
            }
        }
        if let Some(slot) = last_active {
            levels[slot] *= 2;
        }
        for (slot, level) in levels.iter_mut().enumerate().skip(14) {
            if Some(slot) != last_active && before.is_none_or(|old| old.levels[slot] > 0) {
                let [a, b] = self.seat(slot);
                *level += (*level).min(a).min(b);
            }
        }
        Stats {
            attributes,
            potential,
            levels,
            last_active,
        }
    }

    pub fn seat(&self, slot: usize) -> [u8; 2] {
        let start = 32 + slot * 2;
        [self.base[start], self.base[start + 1]]
    }

    // 按基础面板顺序（HP 在前），分别取当前值和单项升档后的值。
    fn attributes(&self) -> ([u16; 8], [u16; 8]) {
        let mut values = self.base;
        values[..10].sort_unstable();
        for triple in values[10..31].as_chunks_mut::<3>().0 {
            triple.sort_unstable();
        }
        let attrs = |extra: usize| {
            std::array::from_fn(|i| {
                if i == 0 {
                    154 + values[3 + extra..7 + extra]
                        .iter()
                        .map(|&x| u16::from(x))
                        .sum::<u16>()
                } else {
                    36 + u16::from(values[8 + 3 * i + extra])
                }
            })
        };
        (attrs(0), attrs(1))
    }
}

pub(super) struct Stats {
    pub attributes: [u16; 8],
    pub potential: [u16; 8],
    pub levels: [u8; 16],
    pub last_active: Option<usize>,
}

fn skill_order(mut values: [u8; 256]) -> [usize; 16] {
    let (mut a, mut b) = (0, 0);
    let mut draw = || {
        a = (a + 1) % 256;
        b = (b + usize::from(values[a])) % 256;
        values.swap(a, b);
        values[usize::from(values[a].wrapping_add(values[b]))]
    };
    let mut ids: [usize; 40] = std::array::from_fn(|i| i);
    let mut j = 0;
    for _ in 0..2 {
        for i in 0..40 {
            let random = u16::from_be_bytes([draw(), draw()]);
            j = (j + usize::from(random) + ids[i]) % 40;
            ids.swap(i, j);
        }
    }
    std::array::from_fn(|i| ids[i])
}

pub(super) fn upgrade(players: &mut [Player<'_>]) {
    let mut teams: HashMap<_, Vec<_>> = HashMap::new();
    for player in players {
        teams.entry(player.team).or_default().push(player);
    }
    for mut team in teams.into_values().filter(|team| team.len() > 1) {
        // 从后往前保证只读到原始值。按前一位（同名队再看前两位）聚合
        // 可替换的最大值，与逐对比较等价；自己提供的值不会提高自己。
        for i in (5..128).rev() {
            let mut prev = [0; 64];
            let mut prev2 = [0; 64];
            for p in &team {
                let a = usize::from(p.base[i - 1]);
                let b = usize::from(p.base[i - 2]);
                prev[a] = prev[a].max(p.base[i]);
                prev2[b] = prev2[b].max(p.base[i]);
            }
            for p in &mut team {
                let key = usize::from(p.base[i]);
                if i >= 7 {
                    p.base[i] = p.base[i].max(prev[key]);
                }
                if p.name == p.team {
                    p.base[i] = p.base[i].max(prev2[key]);
                }
            }
        }
    }
}
