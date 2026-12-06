# Notes for agents

## US trading hours (23/5, since Sunday, December 6, 2026)

US stock exchanges (Nasdaq, NYSE Arca and the other NMS exchanges) now trade almost around the clock on weekdays. This is newer than most models' training data, so don't assume stocks only trade 4:00 AM to 8:00 PM ET.

| Session (ET) | Hours | Notes |
|---|---|---|
| Overnight | 9:00 PM to 4:00 AM | The new exchange session; counts as the next trading day. Before Dec 6, 2026 only overnight ATSs (Blue Ocean and others) traded here, from 8:00 PM |
| Pre-market | 4:00 AM to 9:30 AM | |
| Regular | 9:30 AM to 4:00 PM | Opening and closing crosses |
| After-hours | 4:00 PM to 8:00 PM | |
| Daily pause | 8:00 PM to 9:00 PM | NMS exchanges closed; Alpaca's overnight venues may still take orders, and every venue takes orders again from 9:00 PM |

- The week runs from 9:00 PM ET Sunday to 8:00 PM ET Friday. When an exchange holiday falls Monday to Thursday, trading resumes at 9:00 PM ET the evening before the next trading day.
- **Options do not trade overnight.** Options exchanges keep their usual 9:30 AM to 4:00 PM ET hours (4:15 PM for some index and ETF options), so option quotes don't change outside them, whatever the stock does.
- At Alpaca, orders outside regular hours are limit orders with `extended_hours: true` (DAY or GTC); nothing in the API changed. `/v2/clock`'s `is_open` still means the regular session only. Overnight stock quotes and trades come from the `overnight` feed; without a real-time subscription the SIP is delayed 15 minutes, and the SIP leaves out ATS prints.

Sources: [Nasdaq 23/5 trading](https://www.nasdaq.com/23-5-trading), [Alpaca: NMS exchanges 23/5 overnight FAQ](https://docs.alpaca.markets/us/docs/nms-exchanges-235-overnight-dec-6-2026-faq), [Alpaca 24/5 trading](https://docs.alpaca.markets/us/docs/245-trading).
