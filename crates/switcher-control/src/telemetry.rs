use super::*;
use switcher_linux::*;
use switcher_usage::{
    Archive, BurnWindow, Calendar, Depletion, ForecastDays, LogSource, PricingTable, QuotaEvent,
    QuotaEventKind, QuotaKey, Range, UsageTotals,
};

impl From<switcher_usage::Error> for Error {
    fn from(_: switcher_usage::Error) -> Self {
        Self::new(500, "usage archive operation failed")
    }
}

fn totals(t: &UsageTotals) -> Value {
    json!({"records":t.records,"tokens":t.tokens.processed(),"cost":t.total_cost().map(|n|n.0 as f64/1e6),
        "unpriced":t.unpriced_records,"cache_savings":t.cache_savings().map(|n|n.0 as f64/1e6)})
}

fn rows<'a>(name: &str, items: impl Iterator<Item = (String, &'a UsageTotals)>) -> Vec<Value> {
    items
        .map(|(key, total)| {
            let mut row = totals(total);
            row[name] = json!(key);
            row
        })
        .collect()
}

fn event(e: &QuotaEvent) -> Value {
    let (kind, target) = match &e.kind {
        QuotaEventKind::Reset { window } => ("reset", format!("{window:?}")),
        QuotaEventKind::Switch { to } => ("switch", to.as_str().to_string()),
        QuotaEventKind::Limit { window } => ("limit", format!("{window:?}")),
    };
    json!({"date":e.at.0,"provider":e.provider.as_str(),"account_id":e.account.as_str(),"kind":kind,"value":target})
}

impl Service {
    pub(super) fn archive(&mut self) -> Result<&mut Archive> {
        if self.archive.is_none() {
            self.archive = Some(Archive::open(
                self.store.path().with_added_extension("usage"),
            )?)
        }
        Ok(self.archive.as_mut().unwrap())
    }

    fn device(&mut self, name: &str, body: &Value) -> Result<Value> {
        let id = string(body.get("name").unwrap_or(&body["device"]))?;
        if id.len() > 128 {
            return Err("invalid device name".into());
        }
        self.store.set_setting(name, id)?;
        Ok(json!({"device":id}))
    }

    pub(super) fn usage(
        &mut self,
        method: &str,
        path: &[&str],
        query: &str,
        body: &Value,
    ) -> Result<Value> {
        let params: HashMap<_, _> = query.split('&').filter_map(|s| s.split_once('=')).collect();
        let option = |key, default| {
            params
                .get(key)
                .copied()
                .unwrap_or(default)
                .trim_end_matches(['d', 'h'])
        };
        let at = now();
        match (method, path) {
            ("PUT", ["tokens", "device"]) => return self.device("tokens.device", body),
            ("POST", ["tokens", "refresh"]) => {
                let sources = LogSource::from_home(&self.home()?);
                let device = self
                    .store
                    .get_settings()?
                    .remove("tokens.device")
                    .unwrap_or_else(|| "local".into());
                let mut records = 0;
                for source in sources {
                    records += self
                        .archive()?
                        .import_source(&device, &source)?
                        .added_records;
                }
                return Ok(json!({"added_records":records,"device":device}));
            }
            ("GET", ["insights", "limits"]) => {
                let days = match option("forecast", "7") {
                    "1" => ForecastDays::One,
                    "7" => ForecastDays::Seven,
                    "30" => ForecastDays::Thirty,
                    _ => return Err("invalid forecast horizon".into()),
                };
                let burn = match option("burn", "6") {
                    "1" => BurnWindow::Hours1,
                    "3" => BurnWindow::Hours3,
                    "6" => BurnWindow::Hours6,
                    "24" => BurnWindow::Hours24,
                    _ => return Err("invalid burn window".into()),
                };
                let mut keys = vec![];
                for p in Provider::ALL {
                    for account in self
                        .store
                        .load_provider_state(p)?
                        .accounts
                        .into_iter()
                        .filter(|a| !a.inactive && a.has_binding)
                    {
                        if let Some((windows, time)) = account.usage.parts() {
                            for w in windows {
                                let key = QuotaKey {
                                    provider: p,
                                    account: account.id.clone(),
                                    window: w.kind.clone(),
                                };
                                self.archive()?.record_quota(&key, time, Some(w))?;
                                if !keys.contains(&key) {
                                    keys.push(key)
                                }
                            }
                        }
                    }
                }
                let f = self.archive()?.forecast(at, days, burn, &keys)?;
                let pools=f.pools.iter().map(|p|{
                    let depletion=match p.depletion {
                        Depletion::Unknown=>Value::Null,
                        Depletion::BeyondHorizon=>json!("beyond horizon"),
                        Depletion::At(t)=>json!(t.0)
                    };
                    json!({"label":format!("{} {:?}",p.provider.as_str(),p.window),"provider":p.provider.as_str(),
                        "accounts":p.accounts,"remaining":p.remaining,"burn_per_hour":p.burn_per_hour,"value":depletion,
                        "next_reset":p.next_reported_reset.map(|t|t.0)})
                }).collect::<Vec<_>>();
                let history=f.history.iter().map(|h|{
                    let samples=h.samples.iter().map(|s|json!([s.observed_at.0,s.used_percent.map(Percent::get)])).collect::<Vec<_>>();
                    json!({"account_id":h.key.account.as_str(),"window":format!("{:?}",h.key.window),"samples":samples})
                }).collect::<Vec<_>>();
                return Ok(
                    json!({"forecast":pools,"horizon":f.horizon.0,"history":history,
                    "burn_rate":pools.iter().map(|p|json!({"label":p["label"],"value":p["burn_per_hour"]})).collect::<Vec<_>>(),
                    "drain":pools.iter().map(|p|json!({"label":p["label"],"value":p["remaining"]})).collect::<Vec<_>>(),
                    "events":f.events.iter().map(event).collect::<Vec<_>>() }),
                );
            }
            (
                "GET",
                ["tokens"] | ["tokens", "ledgers"] | ["insights"] | ["insights", "codex-days"],
            ) => (),
            _ => return Err(missing()),
        }
        let range = match option("range", if path.len() == 2 { "all" } else { "30" }) {
            "today" => Range::Today,
            "7" => Range::Days7,
            "30" => Range::Days30,
            "90" => Range::Days90,
            "365" => Range::Days365,
            "all" => Range::All,
            _ => return Err("invalid range".into()),
        };
        let report =
            self.archive()?
                .insights(range, at, Calendar::SystemLocal, &PricingTable::default())?;
        let r = &report;
        let daily = rows("date", r.by_day.iter().map(|(d, t)| (d.to_string(), t)));
        let computers = rows(
            "computer",
            r.by_computer.iter().map(|(id, t)| (id.clone(), t)),
        );
        match path {
            ["tokens", "ledgers"] => Ok(json!({"ledgers":computers})),
            ["insights", "codex-days"] => Ok(
                json!({"days":rows("date",r.by_day_provider.iter().filter(|((_,p),_)|*p=="codex").map(|((d,_),t)|(d.to_string(),t)))}),
            ),
            ["tokens"] => Ok(
                json!({"daily":daily,"totals":totals(&r.totals),"computer":computers,
                "model":rows("model",r.by_model.iter().map(|((p,m),t)|(format!("{p}/{m}"),t))),
                "provider":rows("provider",r.by_provider.iter().map(|(p,t)|(p.to_string(),t))),"pricing_source":r.pricing_source}),
            ),
            _ => {
                let events = self
                    .archive()?
                    .events(Timestamp(0), at)?
                    .iter()
                    .map(event)
                    .collect::<Vec<_>>();
                Ok(
                    json!({"totals":totals(&r.totals),"daily":daily,"computers":computers,
                    "activity":{"days":r.active_days,"sessions":r.sessions,"busiest_day":r.busiest_day.map(|d|d.to_string()),"busiest_hour":r.busiest_hour.map(|t|t.0)},
                    "streaks":{"current":r.streaks.current_days,"longest":r.streaks.longest_days},
                    "heatmap":r.by_day.iter().map(|(d,t)|json!({"date":d.to_string(),"count":t.records})).collect::<Vec<_>>(),
                    "hours":r.by_hour_of_day.iter().enumerate().map(|(h,t)|json!({"label":h,"value":t.tokens.processed()})).collect::<Vec<_>>(),
                    "models":r.by_model.iter().map(|((p,m),t)|json!({"label":format!("{p}/{m}"),"value":t.tokens.processed()})).collect::<Vec<_>>(),
                    "resets":events.iter().filter(|e|e["kind"]=="reset").collect::<Vec<_>>(),
                    "switches":events.iter().filter(|e|e["kind"]=="switch").collect::<Vec<_>>() }),
                )
            }
        }
    }

    pub(super) fn linux(&mut self, method: &str, path: &[&str], body: &Value) -> Result<Value> {
        let settings = self.store.get_settings()?;
        let name = settings
            .get("system.device")
            .map_or("This computer", String::as_str);
        match (method, path) {
            ("GET" | "POST" | "PATCH", ["awake"]) => self.power(method, body),
            ("PUT", ["system", "device"]) => self.device("system.device", body),
            ("GET", ["system", "apps"] | ["system", "fleet", "apps"]) => {
                let apps = self
                    .metrics
                    .sample(true)
                    .apps
                    .and_then(Reading::value)
                    .map(|load| {
                        load.apps
                            .into_iter()
                            .map(|(name, a)| {
                                json!({
                                    "name":name,"cpu":a.cpu_percent,"gpu":a.gpu_percent,
                                    "processes":a.processes,"resident_bytes":a.resident_bytes
                                })
                            })
                            .collect::<Vec<_>>()
                    });
                if path.len() == 3 {
                    return Ok(
                        json!({"local":{"name":name,"apps":apps},"apps":[],"reporting_peers":0}),
                    );
                }
                Ok(json!({"apps":apps}))
            }
            ("GET", ["system"] | ["system", "fleet"]) => {
                let load = self.metrics.sample(false).host;
                let local = json!({"name":name,"id":"self","cpu":load.cpu_percent.value(),"cores":load.cores,
                    "memory":load.memory.value().and_then(MemoryUsage::percent),"gpu":load.gpu_percent.value().map(Percent::get),"at":load.at.0});
                if path.len() == 1 {
                    return Ok(local);
                }
                let fleet = Fleet::aggregate(name, load, &[], FleetLayout::Auto, &[], None);
                let peaks = fleet.peaks;
                Ok(
                    json!({"local":local,"hosts":[],"automatic":fleet.automatic_selection,"peaks":{
                    "cpu":peaks.cpu.map(|x|x.percent),"memory":peaks.memory.map(|x|x.percent),"gpu":peaks.gpu.map(|x|x.percent)}}),
                )
            }
            _ => Err(missing()),
        }
    }

    fn power(&mut self, method: &str, body: &Value) -> Result<Value> {
        use AwakeState::*;
        let current = self.awake.tick();
        let intent = if let Holding(i) = current.state {
            Some(i)
        } else {
            None
        };
        let mut opts = intent.map(|i| i.options).unwrap_or(self.awake_options);
        let status = if method == "GET" {
            current
        } else {
            let enabled = body
                .get("enabled")
                .map(boolean)
                .transpose()?
                .unwrap_or(method == "POST" || intent.is_some());
            if let Some(v) = body.get("display_sleep") {
                opts.allow_display_sleep = boolean(v)?;
            }
            if let Some(v) = body.get("lid") {
                opts.keep_on_lid_close = boolean(v)?;
            }
            if let Some(v) = body.get("battery") {
                opts.battery_cutoff = if v.is_null() {
                    None
                } else {
                    Some(Percent::new(
                        serde_json::from_value(v.clone())
                            .map_err(|_| "invalid battery threshold")?,
                    )?)
                };
            }
            let duration = if let Some(v) = body.get("seconds") {
                HoldDuration::For(DurationSecs(
                    v.as_i64().filter(|s| *s > 0).ok_or("invalid duration")?,
                ))
            } else if let Some(v) = body.get("until") {
                HoldDuration::Until(Timestamp(
                    v.as_i64()
                        .filter(|t| *t > now().0)
                        .ok_or("invalid deadline")?,
                ))
            } else if method == "PATCH" {
                intent
                    .and_then(|i| i.until)
                    .map_or(HoldDuration::Indefinite, HoldDuration::Until)
            } else {
                HoldDuration::Indefinite
            };
            if enabled {
                self.awake.start(duration, opts)
            } else {
                self.awake.cancel()
            }
        };
        if let Failed(e) = status.state {
            if method != "GET" {
                return Err(Error::new(409, format!("systemd inhibitor: {e:?}")));
            }
        }
        self.awake_options = opts;
        let (state, until) = match status.state {
            Holding(i) => ("holding".into(), i.until.map(|t| t.0)),
            other => (format!("{other:?}"), None),
        };
        Ok(
            json!({"display_sleep":opts.allow_display_sleep,"lid":opts.keep_on_lid_close,
                "battery_cutoff":opts.battery_cutoff.map(Percent::get),"enabled":matches!(status.state,Holding(_)),"state":state,"until":until,"battery":status.battery.value().map(|b|b.percent.get())}),
        )
    }
}
