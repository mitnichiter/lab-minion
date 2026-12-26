begin;
create schema if not exists extensions;
create schema minion_private;
revoke all on schema minion_private from public, anon, authenticated;
alter default privileges in schema minion_private revoke execute on functions from public;
alter default privileges in schema public revoke execute on functions from public;

create table public.labs (
  lab_id uuid primary key default gen_random_uuid(),
  name text not null check (length(name) between 1 and 120),
  created_at timestamptz not null default now()
);
create table public.lab_memberships (
  user_id uuid not null references auth.users(id) on delete cascade,
  lab_id uuid not null references public.labs on delete cascade,
  role text not null check (role in ('admin','technician','viewer')),
  primary key(user_id,lab_id)
);
create index on public.lab_memberships(lab_id,user_id);
create table public.computers (
  device_id uuid primary key, lab_id uuid not null references public.labs,
  name text not null check(length(name) between 1 and 120),
  enrolled_at timestamptz not null default now(), last_seen_at timestamptz,
  unique(device_id,lab_id)
);
create table minion_private.device_credentials (
  device_id uuid primary key references public.computers on delete cascade,
  token_hash bytea not null unique check(octet_length(token_hash)=32),
  lan_secret_base64 text not null,
  status text not null default 'active' check(status in ('active','revoked')),
  active_boot_id uuid, active_boot_started_at timestamptz,
  last_ingest_at timestamptz, last_sync_at timestamptz
);
create table minion_private.enrollment_codes (
  code_hash bytea primary key check(octet_length(code_hash)=32),
  lab_id uuid not null references public.labs on delete cascade,
  name text not null check(length(name) between 1 and 120),
  created_by uuid not null references auth.users,
  expires_at timestamptz not null, used_at timestamptz, created_at timestamptz not null default now()
);
create table minion_private.boot_sessions (
  device_id uuid not null references public.computers on delete cascade,
  boot_id uuid not null, started_at timestamptz not null, was_active boolean not null default false,
  primary key(device_id,boot_id)
);
-- Integer wire fields stay exact through Edge/Android JSON; never silently round a Rust u64.
create table public.latest_metrics (
  device_id uuid primary key, lab_id uuid not null,
  boot_id uuid not null, sequence numeric(20,0) not null check(sequence between 0 and 9007199254740991),
  observed_at timestamptz not null, received_at timestamptz not null,
  sample jsonb not null, foreign key(device_id,lab_id) references public.computers(device_id,lab_id) on delete cascade
);
create table public.metric_history (
  device_id uuid not null, lab_id uuid not null, boot_id uuid not null,
  first_sequence numeric(20,0) not null check(first_sequence between 0 and 9007199254740991),
  last_sequence numeric(20,0) not null check(last_sequence between first_sequence and 9007199254740991),
  bucket_start timestamptz not null, bucket_end timestamptz not null,
  sample jsonb not null, received_at timestamptz not null default now(),
  primary key(device_id,boot_id,first_sequence,last_sequence),
  foreign key(device_id,lab_id) references public.computers(device_id,lab_id) on delete cascade,
  check(bucket_end>bucket_start and bucket_end<=bucket_start+interval '5 minutes')
);
create index on public.metric_history(lab_id,bucket_start desc);
create table public.metric_hourly (
  device_id uuid not null, lab_id uuid not null, hour_start timestamptz not null,
  sample_count bigint not null check(sample_count between 1 and 9007199254740991),
  cpu_weighted_sum numeric not null check(cpu_weighted_sum>=0),
  cpu_sample_count bigint not null check(cpu_sample_count between 0 and 9007199254740991),
  cpu_peak_percent numeric check(cpu_peak_percent between 0 and 100),
  memory_weighted_sum numeric not null check(memory_weighted_sum>=0),
  memory_peak_bytes numeric not null check(memory_peak_bytes between 0 and 9007199254740991),
  primary key(device_id,hour_start), foreign key(device_id,lab_id) references public.computers(device_id,lab_id) on delete cascade
);
create table public.device_commands (
  command_id uuid primary key default gen_random_uuid(), device_id uuid not null, lab_id uuid not null,
  kind text not null check(kind in ('lock','unlock')), payload jsonb not null,
  issued_at timestamptz not null default now(), expires_at timestamptz not null,
  actor uuid not null references auth.users, status text not null default 'queued' check(status in ('queued','applied','failed','expired')),
  error text, completed_at timestamptz,
  foreign key(device_id,lab_id) references public.computers(device_id,lab_id) on delete cascade,
  check(expires_at>issued_at and expires_at<=issued_at+interval '5 minutes')
);
create index on public.device_commands(device_id,issued_at) where status='queued';
create table public.website_policies (
  device_id uuid primary key, lab_id uuid not null, policy_id uuid not null,
  version numeric(20,0) not null check(version between 1 and 9007199254740991), blocked_urls jsonb not null, allowed_urls jsonb not null,
  updated_at timestamptz not null default now(), updated_by uuid not null references auth.users,
  foreign key(device_id,lab_id) references public.computers(device_id,lab_id) on delete cascade
);
create table public.audit_events (
  event_id uuid primary key, device_id uuid not null, lab_id uuid not null,
  actor text not null check(length(actor) between 1 and 200), action text not null check(length(action) between 1 and 100),
  occurred_at timestamptz not null, received_at timestamptz not null default now(), command_id uuid,
  outcome text not null check(length(outcome) between 1 and 100), details jsonb not null check(octet_length(details::text)<=8192),
  foreign key(device_id,lab_id) references public.computers(device_id,lab_id) on delete cascade
);
create index on public.audit_events(lab_id,occurred_at desc);
create table public.alerts (
  alert_id uuid primary key default gen_random_uuid(), device_id uuid not null, lab_id uuid not null,
  kind text not null check(kind='missed_checkin'), opened_at timestamptz not null default now(), resolved_at timestamptz,
  foreign key(device_id,lab_id) references public.computers(device_id,lab_id) on delete cascade
);
create unique index on public.alerts(device_id,kind) where resolved_at is null;
create table public.faults (
  fault_id uuid primary key default gen_random_uuid(), device_id uuid not null, lab_id uuid not null,
  summary text not null check(length(summary) between 1 and 2000), status text not null default 'open' check(status in ('open','resolved')),
  created_by uuid not null default auth.uid() references auth.users, created_at timestamptz not null default now(),
  foreign key(device_id,lab_id) references public.computers(device_id,lab_id) on delete cascade,
  unique(fault_id,device_id,lab_id)
);
create table public.repairs (
  repair_id uuid primary key default gen_random_uuid(), fault_id uuid not null,
  device_id uuid not null, lab_id uuid not null, notes text not null check(length(notes) between 1 and 4000),
  performed_by uuid not null default auth.uid() references auth.users, performed_at timestamptz not null default now(),
  foreign key(device_id,lab_id) references public.computers(device_id,lab_id) on delete cascade,
  foreign key(fault_id,device_id,lab_id) references public.faults(fault_id,device_id,lab_id)
);
create table public.maintenance (
  maintenance_id uuid primary key default gen_random_uuid(), device_id uuid not null, lab_id uuid not null,
  summary text not null check(length(summary) between 1 and 2000), due_at timestamptz not null,
  completed_at timestamptz, created_by uuid not null default auth.uid() references auth.users,
  foreign key(device_id,lab_id) references public.computers(device_id,lab_id) on delete cascade
);

create function public.minion_has_role(p_lab uuid,p_roles text[] default array['admin','technician','viewer'])
returns boolean language sql stable security definer set search_path='' as $$
 select exists(select 1 from public.lab_memberships where lab_id=p_lab and user_id=auth.uid() and role=any(p_roles));
$$;
revoke all on function public.minion_has_role(uuid,text[]) from public,anon;
grant execute on function public.minion_has_role(uuid,text[]) to authenticated;
create function public.minion_create_lab(p_name text) returns uuid language plpgsql security definer set search_path='' as $$
declare v_id uuid;
begin
 if auth.uid() is null then raise exception 'Authentication required' using errcode='42501'; end if;
 insert into public.labs(name) values(p_name) returning lab_id into v_id;
 insert into public.lab_memberships values(auth.uid(),v_id,'admin');
 return v_id;
end; $$;
revoke all on function public.minion_create_lab(text) from public,anon;
grant execute on function public.minion_create_lab(text) to authenticated;

do $$ declare t text; begin
 foreach t in array array['labs','lab_memberships','computers','latest_metrics','metric_history','metric_hourly','device_commands','website_policies','audit_events','alerts','faults','repairs','maintenance'] loop
 execute format('alter table public.%I enable row level security',t);
 execute format('revoke all on public.%I from anon, authenticated',t);
 execute format('grant select on public.%I to authenticated',t);
 execute format('create policy lab_read on public.%I for select to authenticated using(public.minion_has_role(lab_id))',t);
 end loop;
 foreach t in array array['faults','repairs','maintenance'] loop
 execute format('grant insert, update, delete on public.%I to authenticated',t);
 execute format('create policy staff_write on public.%I for all to authenticated using(public.minion_has_role(lab_id,array[''admin'',''technician''])) with check(public.minion_has_role(lab_id,array[''admin'',''technician'']))',t);
 end loop;
end $$;
grant insert,update,delete on public.lab_memberships to authenticated;
create policy admin_membership_write on public.lab_memberships for all to authenticated
 using(user_id<>auth.uid() and public.minion_has_role(lab_id,array['admin'])) with check(user_id<>auth.uid() and public.minion_has_role(lab_id,array['admin']));
grant update on public.labs to authenticated;
create policy admin_lab_update on public.labs for update to authenticated using(public.minion_has_role(lab_id,array['admin'])) with check(public.minion_has_role(lab_id,array['admin']));

create function public.minion_create_enrollment(p_actor uuid,p_lab uuid,p_name text,p_code_hash text,p_ttl integer)
returns void language plpgsql security definer set search_path='' as $$
begin
 if not exists(select 1 from public.lab_memberships where user_id=p_actor and lab_id=p_lab and role='admin') then raise exception 'Forbidden' using errcode='42501'; end if;
 if p_ttl not between 60 and 3600 or p_code_hash !~ '^[0-9a-f]{64}$' then raise exception 'Invalid enrollment'; end if;
 perform 1 from public.labs where lab_id=p_lab for update;
 if (select count(*) from minion_private.enrollment_codes where lab_id=p_lab and created_at>now()-interval '1 hour')>=100 then raise exception 'Enrollment rate limit'; end if;
 insert into minion_private.enrollment_codes(code_hash,lab_id,name,created_by,expires_at)
 values(decode(p_code_hash,'hex'),p_lab,p_name,p_actor,now()+make_interval(secs=>p_ttl));
end; $$;
create function public.minion_enroll(p_code_hash text,p_device uuid,p_name text,p_lan_secret text,p_token_hash text)
returns jsonb language plpgsql security definer set search_path='' as $$
declare v_code minion_private.enrollment_codes;
begin
 if p_code_hash !~ '^[0-9a-f]{64}$' or p_token_hash !~ '^[0-9a-f]{64}$' or length(p_lan_secret)<>44 or octet_length(decode(p_lan_secret,'base64'))<>32 then raise exception 'Invalid enrollment'; end if;
 update minion_private.enrollment_codes set used_at=now() where code_hash=decode(p_code_hash,'hex') and used_at is null and expires_at>now() returning * into v_code;
 if not found then raise exception 'Invalid or expired enrollment' using errcode='28000'; end if;
 insert into public.computers(device_id,lab_id,name) values(p_device,v_code.lab_id,p_name);
 insert into minion_private.device_credentials(device_id,token_hash,lan_secret_base64) values(p_device,decode(p_token_hash,'hex'),p_lan_secret);
 insert into public.audit_events(event_id,device_id,lab_id,actor,action,occurred_at,outcome,details)
 values(gen_random_uuid(),p_device,v_code.lab_id,v_code.created_by::text,'device.enrolled',now(),'success','{}');
 return jsonb_build_object('device_id',p_device,'lab_id',v_code.lab_id);
end; $$;

create function minion_private.exact_keys(v jsonb, keys text[]) returns boolean language sql immutable set search_path='' as $$
 select jsonb_typeof(v)='object' and (select array_agg(k order by k) from jsonb_object_keys(v) k)=(select array_agg(k order by k) from unnest(keys) k);
$$;
create function minion_private.uint(v jsonb) returns boolean language sql immutable set search_path='' as $$
 select coalesce(jsonb_typeof(v)='number' and v::text ~ '^[0-9]+$' and (v::text)::numeric<=9007199254740991,false);
$$;
create function minion_private.percent(v jsonb) returns boolean language sql immutable set search_path='' as $$
 select coalesce(v='null'::jsonb or (jsonb_typeof(v)='number' and (v::text)::numeric between 0 and 100),false);
$$;
create function minion_private.validate_sample(s jsonb,p_device uuid) returns void language plpgsql set search_path='' as $$
declare v jsonb;
begin
 if not minion_private.exact_keys(s,array['schema_version','device_id','boot_id','sequence','observed_at','uptime_secs','cpu_percent','memory_used_bytes','memory_total_bytes','disks','networks','processes','capabilities']) or s->'schema_version' is distinct from '1'::jsonb or (s->>'device_id')::uuid is distinct from p_device then raise exception 'Invalid sample schema'; end if;
 perform (s->>'boot_id')::uuid; perform (s->>'observed_at')::timestamptz;
 if not minion_private.uint(s->'sequence') or not minion_private.uint(s->'uptime_secs') or (s->>'uptime_secs')::numeric>315576000 or not minion_private.percent(s->'cpu_percent') or not minion_private.uint(s->'memory_used_bytes') or not minion_private.uint(s->'memory_total_bytes') or (s->>'memory_used_bytes')::numeric>(s->>'memory_total_bytes')::numeric then raise exception 'Invalid sample bounds'; end if;
 if jsonb_typeof(s->'disks')<>'array' or jsonb_array_length(s->'disks')>128 or jsonb_typeof(s->'networks')<>'array' or jsonb_array_length(s->'networks')>128 or jsonb_typeof(s->'processes')<>'array' or jsonb_array_length(s->'processes')>30 then raise exception 'Invalid metric arrays'; end if;
 for v in select * from jsonb_array_elements(s->'disks') loop
 if not minion_private.exact_keys(v,array['mount','total_bytes','available_bytes']) or jsonb_typeof(v->'mount')<>'string' or length(v->>'mount') not between 1 and 256 or not minion_private.uint(v->'total_bytes') or not minion_private.uint(v->'available_bytes') or (v->>'available_bytes')::numeric>(v->>'total_bytes')::numeric then raise exception 'Invalid disk'; end if;
 end loop;
 for v in select * from jsonb_array_elements(s->'networks') loop
 if not minion_private.exact_keys(v,array['interface','received_bytes_per_sec','transmitted_bytes_per_sec']) or jsonb_typeof(v->'interface')<>'string' or length(v->>'interface') not between 1 and 256 then raise exception 'Invalid network'; end if;
 if not (v->'received_bytes_per_sec'='null'::jsonb or (jsonb_typeof(v->'received_bytes_per_sec')='number' and (v->>'received_bytes_per_sec')::numeric between 0 and 1000000000000000)) or not (v->'transmitted_bytes_per_sec'='null'::jsonb or (jsonb_typeof(v->'transmitted_bytes_per_sec')='number' and (v->>'transmitted_bytes_per_sec')::numeric between 0 and 1000000000000000)) then raise exception 'Invalid network rate'; end if;
 end loop;
 for v in select * from jsonb_array_elements(s->'processes') loop
 if not minion_private.exact_keys(v,array['pid','name','cpu_percent','memory_bytes']) or not minion_private.uint(v->'pid') or (v->>'pid')::numeric>4294967295 or jsonb_typeof(v->'name')<>'string' or length(v->>'name') not between 1 and 256 or not minion_private.percent(v->'cpu_percent') or v->'cpu_percent'='null'::jsonb or not minion_private.uint(v->'memory_bytes') then raise exception 'Invalid process'; end if;
 end loop;
 if not minion_private.exact_keys(s->'capabilities',array['screen_capture','input_lock','temperatures','website_policy']) or exists(select 1 from jsonb_each(s->'capabilities') c where jsonb_typeof(c.value)<>'boolean') then raise exception 'Invalid capabilities'; end if;
end; $$;
create function minion_private.validate_history(h jsonb,p_device uuid,p_now timestamptz) returns void language plpgsql set search_path='' as $$
declare k text; v_start timestamptz; v_end timestamptz;
begin
 if not minion_private.exact_keys(h,array['schema_version','device_id','boot_id','bucket_start','bucket_end','first_sequence','last_sequence','sample_count','cpu_avg_percent','cpu_peak_percent','memory_avg_bytes','memory_peak_bytes','memory_total_bytes','min_disk_available_bytes']) or h->'schema_version' is distinct from '1'::jsonb or (h->>'device_id')::uuid is distinct from p_device then raise exception 'Invalid history schema'; end if;
 perform (h->>'boot_id')::uuid; v_start:=(h->>'bucket_start')::timestamptz; v_end:=(h->>'bucket_end')::timestamptz;
 if v_start<p_now-interval '7 days' or v_end>p_now+interval '30 seconds' or v_end<=v_start or v_end>v_start+interval '5 minutes' then raise exception 'Invalid bucket time'; end if;
 foreach k in array array['first_sequence','last_sequence','sample_count','memory_avg_bytes','memory_peak_bytes','memory_total_bytes'] loop
 if not minion_private.uint(h->k) then raise exception 'Invalid bucket integer'; end if;
 end loop;
 if (h->>'first_sequence')::numeric>(h->>'last_sequence')::numeric or (h->>'sample_count')::numeric not between 1 and 10000 or (h->>'memory_avg_bytes')::numeric>(h->>'memory_peak_bytes')::numeric or (h->>'memory_peak_bytes')::numeric>(h->>'memory_total_bytes')::numeric or not minion_private.percent(h->'cpu_avg_percent') or not minion_private.percent(h->'cpu_peak_percent') or ((h->'cpu_avg_percent'='null'::jsonb)<>(h->'cpu_peak_percent'='null'::jsonb)) or ((h->>'cpu_avg_percent')::numeric>(h->>'cpu_peak_percent')::numeric) or not(h->'min_disk_available_bytes'='null'::jsonb or minion_private.uint(h->'min_disk_available_bytes')) then raise exception 'Invalid bucket bounds'; end if;
end; $$;

create function public.minion_ingest(p_token_hash text,p_payload jsonb) returns jsonb language plpgsql security definer set search_path='' as $$
declare c minion_private.device_credentials; v_lab uuid; s jsonb; h jsonb; v_now timestamptz:=clock_timestamp(); v_boot uuid; v_start timestamptz; v_observed timestamptz; old public.latest_metrics; v_known boolean; v_advance boolean:=false; v_count bigint:=0; v_rows integer;
begin
 if p_token_hash !~ '^[0-9a-f]{64}$' then raise exception 'Unauthorized' using errcode='28000'; end if;
 select * into c from minion_private.device_credentials where token_hash=decode(p_token_hash,'hex') and status='active' for update;
 if not found then raise exception 'Unauthorized' using errcode='28000'; end if;
 if c.last_ingest_at>v_now-interval '1 second' then raise exception 'Rate limit' using errcode='54000'; end if;
 if octet_length(p_payload::text)>1048576 or not minion_private.exact_keys(p_payload,array['schema_version','latest','history']) or p_payload->'schema_version' is distinct from '1'::jsonb or jsonb_typeof(p_payload->'history')<>'array' or jsonb_array_length(p_payload->'history')>100 then raise exception 'Invalid ingest envelope'; end if;
 select lab_id into v_lab from public.computers where device_id=c.device_id;
 s:=p_payload->'latest'; perform minion_private.validate_sample(s,c.device_id);
 v_boot:=(s->>'boot_id')::uuid; v_observed:=(s->>'observed_at')::timestamptz;
 if v_observed>v_now+interval '30 seconds' or v_observed<v_now-interval '7 days' then raise exception 'Invalid sample time'; end if;
 v_start:=v_observed-make_interval(secs=>(s->>'uptime_secs')::double precision);
 select * into old from public.latest_metrics where device_id=c.device_id;
 select exists(select 1 from minion_private.boot_sessions where device_id=c.device_id and boot_id=v_boot and was_active) into v_known;
 if v_observed>=v_now-interval '120 seconds' then
 if c.active_boot_id=v_boot then
 v_advance:=old.device_id is null or ((s->>'sequence')::numeric>old.sequence and v_observed>=old.observed_at);
 elsif not v_known and (c.active_boot_started_at is null or (v_start>c.active_boot_started_at and v_observed>old.observed_at)) then
 v_advance:=true;
 update minion_private.device_credentials set active_boot_id=v_boot,active_boot_started_at=v_start where device_id=c.device_id;
 end if;
 end if;
 insert into minion_private.boot_sessions as b(device_id,boot_id,started_at,was_active) values(c.device_id,v_boot,v_start,v_advance) on conflict(device_id,boot_id) do update set was_active=b.was_active or excluded.was_active;
 for h in select * from jsonb_array_elements(p_payload->'history') loop
 perform minion_private.validate_history(h,c.device_id,v_now);
 insert into minion_private.boot_sessions(device_id,boot_id,started_at) values(c.device_id,(h->>'boot_id')::uuid,(h->>'bucket_start')::timestamptz) on conflict do nothing;
 insert into public.metric_history(device_id,lab_id,boot_id,first_sequence,last_sequence,bucket_start,bucket_end,sample)
 values(c.device_id,v_lab,(h->>'boot_id')::uuid,(h->>'first_sequence')::numeric,(h->>'last_sequence')::numeric,(h->>'bucket_start')::timestamptz,(h->>'bucket_end')::timestamptz,h) on conflict do nothing;
 get diagnostics v_rows=row_count; v_count:=v_count+1;
 if v_rows=1 then
 insert into public.metric_hourly as m(device_id,lab_id,hour_start,sample_count,cpu_weighted_sum,cpu_sample_count,cpu_peak_percent,memory_weighted_sum,memory_peak_bytes)
 values(c.device_id,v_lab,date_trunc('hour',(h->>'bucket_start')::timestamptz),(h->>'sample_count')::bigint,coalesce((h->>'cpu_avg_percent')::numeric,0)*(h->>'sample_count')::bigint,case when h->'cpu_avg_percent'='null'::jsonb then 0 else (h->>'sample_count')::bigint end,(h->>'cpu_peak_percent')::numeric,(h->>'memory_avg_bytes')::numeric*(h->>'sample_count')::bigint,(h->>'memory_peak_bytes')::numeric)
 on conflict(device_id,hour_start) do update set sample_count=m.sample_count+excluded.sample_count,cpu_weighted_sum=m.cpu_weighted_sum+excluded.cpu_weighted_sum,cpu_sample_count=m.cpu_sample_count+excluded.cpu_sample_count,cpu_peak_percent=greatest(m.cpu_peak_percent,excluded.cpu_peak_percent),memory_weighted_sum=m.memory_weighted_sum+excluded.memory_weighted_sum,memory_peak_bytes=greatest(m.memory_peak_bytes,excluded.memory_peak_bytes);
 end if;
 end loop;
 if v_advance then
 insert into public.latest_metrics values(c.device_id,v_lab,v_boot,(s->>'sequence')::numeric,v_observed,v_now,s)
 on conflict(device_id) do update set boot_id=excluded.boot_id,sequence=excluded.sequence,observed_at=excluded.observed_at,received_at=excluded.received_at,sample=excluded.sample;
 update public.computers set last_seen_at=v_now where device_id=c.device_id;
 update public.alerts set resolved_at=v_now where device_id=c.device_id and resolved_at is null;
 end if;
 update minion_private.device_credentials set last_ingest_at=v_now where device_id=c.device_id;
 return jsonb_build_object('accepted',true,'latest_advanced',v_advance,'history_accepted',v_count,'server_received_at',v_now);
end; $$;

create function public.minion_grant_material(p_actor uuid,p_device uuid,p_scopes text[],p_ttl integer,p_jti uuid)
returns jsonb language plpgsql security definer set search_path='' as $$
declare v_lab uuid; v_role text; v_secret text;
begin
 select c.lab_id,m.role,d.lan_secret_base64 into v_lab,v_role,v_secret from public.computers c join public.lab_memberships m on m.lab_id=c.lab_id and m.user_id=p_actor join minion_private.device_credentials d on d.device_id=c.device_id and d.status='active' where c.device_id=p_device;
 if not found or p_ttl not between 1 and 3600 or cardinality(p_scopes) not between 1 and 5 or not p_scopes<@array['telemetry:read','screen:view','session:lock','policy:write','audit:read'] or (v_role='viewer' and not p_scopes<@array['telemetry:read']) then raise exception 'Forbidden' using errcode='42501'; end if;
 insert into public.audit_events(event_id,device_id,lab_id,actor,action,occurred_at,outcome,details)
 values(p_jti,p_device,v_lab,p_actor::text,'control.grant',now(),'issued',jsonb_build_object('scopes',p_scopes,'ttl_secs',p_ttl,'jti',p_jti));
 return jsonb_build_object('lan_secret_base64',v_secret);
end; $$;

create function public.minion_queue_command(p_device uuid,p_kind text,p_payload jsonb,p_ttl integer default 60)
returns uuid language plpgsql security definer set search_path='' as $$
declare v_lab uuid; v_id uuid;
begin
 select lab_id into v_lab from public.computers where device_id=p_device for update;
 if not public.minion_has_role(v_lab,array['admin','technician']) then raise exception 'Forbidden' using errcode='42501'; end if;
 if p_ttl not between 1 and 300 or p_kind not in ('lock','unlock') then raise exception 'Invalid command'; end if;
 if p_kind='lock' then
 if not minion_private.exact_keys(p_payload,array['duration_secs','message']) or not minion_private.uint(p_payload->'duration_secs') or (p_payload->>'duration_secs')::numeric not between 1 and 300 or jsonb_typeof(p_payload->'message')<>'string' or length(p_payload->>'message') not between 1 and 500 then raise exception 'Invalid lock'; end if;
 elsif p_payload<>'null'::jsonb then raise exception 'Unlock payload must be null'; end if;
 if (select count(*) from public.device_commands where device_id=p_device and status='queued' and expires_at>now())>=100 then raise exception 'Command queue full'; end if;
 insert into public.device_commands(device_id,lab_id,kind,payload,expires_at,actor) values(p_device,v_lab,p_kind,p_payload,now()+make_interval(secs=>p_ttl),auth.uid()) returning command_id into v_id;
 insert into public.audit_events values(gen_random_uuid(),p_device,v_lab,auth.uid()::text,'command.queued',now(),now(),v_id,'queued',jsonb_build_object('kind',p_kind));
 return v_id;
end; $$;
create function minion_private.canonical_filter(p_rule text) returns text language plpgsql immutable set search_path='' as $$
declare v_rest text:=p_rule; v_scheme text:=''; v_authority text; v_host text; v_path text:=''; v_dot text:=''; part text; v_ip inet;
begin
 if p_rule='*' then return p_rule; end if;
 if p_rule is null or length(p_rule) not between 1 and 2048 or p_rule~'[[:space:][:cntrl:]@?#\\*]' then raise exception 'Unsupported URL filter'; end if;
 if strpos(v_rest,'://')>0 then
 v_scheme:=lower(split_part(v_rest,'://',1));
 if v_scheme not in ('http','https') then raise exception 'Unsupported scheme'; end if;
 v_rest:=substr(v_rest,strpos(v_rest,'://')+3); v_scheme:=v_scheme||'://';
 end if;
 if strpos(v_rest,'/')>0 then v_authority:=split_part(v_rest,'/',1); v_path:=substr(v_rest,strpos(v_rest,'/')); else v_authority:=v_rest; end if;
 if left(v_authority,1)='.' then v_dot:='.'; v_authority:=substr(v_authority,2); end if;
 if length(v_authority) not between 1 and 253 or v_authority!~'^[A-Za-z0-9.-]+$' then raise exception 'Invalid host'; end if;
 foreach part in array string_to_array(v_authority,'.') loop
 if length(part) not between 1 and 63 or part!~'^[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?$' then raise exception 'Invalid host label'; end if;
 end loop;
 v_host:=lower(v_authority);
 if v_host~'(^|\.)[0-9]+$' then
 v_ip:=v_host::inet;
 if family(v_ip)<>4 or masklen(v_ip)<>32 or host(v_ip)<>v_host then raise exception 'Use standard dotted IPv4'; end if;
 end if;
 return v_scheme||v_dot||v_host||v_path;
end; $$;

create function public.minion_set_website_policy(p_device uuid,p_policy jsonb) returns void language plpgsql security definer set search_path='' as $$
declare v_lab uuid; r text;
begin
 select lab_id into v_lab from public.computers where device_id=p_device for update;
 if not public.minion_has_role(v_lab,array['admin','technician']) then raise exception 'Forbidden' using errcode='42501'; end if;
 if not minion_private.exact_keys(p_policy,array['policy_id','version','blocked_urls','allowed_urls']) or (p_policy->>'policy_id')::uuid='00000000-0000-0000-0000-000000000000'::uuid or not minion_private.uint(p_policy->'version') or (p_policy->>'version')::numeric<1 or jsonb_typeof(p_policy->'blocked_urls')<>'array' or jsonb_typeof(p_policy->'allowed_urls')<>'array' or jsonb_array_length(p_policy->'blocked_urls')>1000 or jsonb_array_length(p_policy->'allowed_urls')>1000 then raise exception 'Invalid policy'; end if;
 if exists(select 1 from jsonb_array_elements((p_policy->'blocked_urls')||(p_policy->'allowed_urls')) x where jsonb_typeof(x)<>'string') then raise exception 'Invalid rule'; end if;
 for r in select jsonb_array_elements_text((p_policy->'blocked_urls')||(p_policy->'allowed_urls')) loop
 perform minion_private.canonical_filter(r);
 end loop;
 if (select count(*)<>count(distinct minion_private.canonical_filter(value)) from jsonb_array_elements_text((p_policy->'blocked_urls')||(p_policy->'allowed_urls'))) then raise exception 'Duplicate or conflicting rules'; end if;
 if exists(select 1 from public.website_policies where device_id=p_device and version>=(p_policy->>'version')::numeric) then raise exception 'Policy version must increase'; end if;
 insert into public.website_policies values(p_device,v_lab,(p_policy->>'policy_id')::uuid,(p_policy->>'version')::numeric,p_policy->'blocked_urls',p_policy->'allowed_urls',now(),auth.uid())
 on conflict(device_id) do update set policy_id=excluded.policy_id,version=excluded.version,blocked_urls=excluded.blocked_urls,allowed_urls=excluded.allowed_urls,updated_at=excluded.updated_at,updated_by=excluded.updated_by;
 insert into public.audit_events values(gen_random_uuid(),p_device,v_lab,auth.uid()::text,'policy.saved',now(),now(),null,'saved',jsonb_build_object('policy_id',p_policy->'policy_id','version',p_policy->'version'));
end; $$;

create function public.minion_device_sync(p_token_hash text,p_payload jsonb) returns jsonb language plpgsql security definer set search_path='' as $$
declare c minion_private.device_credentials; v_lab uuid; e jsonb; v_now timestamptz:=clock_timestamp(); v_commands jsonb; v_policies jsonb;
begin
 if p_token_hash !~ '^[0-9a-f]{64}$' then raise exception 'Unauthorized' using errcode='28000'; end if;
 select * into c from minion_private.device_credentials where token_hash=decode(p_token_hash,'hex') and status='active' for update;
 if not found then raise exception 'Unauthorized' using errcode='28000'; end if;
 if c.last_sync_at>v_now-interval '2 seconds' then raise exception 'Rate limit' using errcode='54000'; end if;
 if octet_length(p_payload::text)>1048576 or not minion_private.exact_keys(p_payload,array['schema_version','audit','command_results']) or p_payload->'schema_version' is distinct from '1'::jsonb or jsonb_typeof(p_payload->'audit')<>'array' or jsonb_array_length(p_payload->'audit')>100 or jsonb_typeof(p_payload->'command_results')<>'array' or jsonb_array_length(p_payload->'command_results')>100 then raise exception 'Invalid sync'; end if;
 select lab_id into v_lab from public.computers where device_id=c.device_id;
 for e in select * from jsonb_array_elements(p_payload->'audit') loop
 if not minion_private.exact_keys(e,array['event_id','device_id','actor','action','occurred_at','command_id','outcome','details']) or (e->>'device_id')::uuid is distinct from c.device_id or jsonb_typeof(e->'actor')<>'string' or length(e->>'actor') not between 1 and 200 or (e->>'occurred_at')::timestamptz>v_now+interval '30 seconds' or (e->>'occurred_at')::timestamptz<v_now-interval '7 days' or octet_length((e->'details')::text)>8192 then raise exception 'Invalid audit'; end if;
 insert into public.audit_events(event_id,device_id,lab_id,actor,action,occurred_at,command_id,outcome,details)
 values((e->>'event_id')::uuid,c.device_id,v_lab,'device:'||c.device_id::text,e->>'action',(e->>'occurred_at')::timestamptz,(e->>'command_id')::uuid,e->>'outcome',e->'details') on conflict do nothing;
 end loop;
 update public.device_commands set status='expired',completed_at=v_now where device_id=c.device_id and status='queued' and expires_at<=v_now;
 for e in select * from jsonb_array_elements(p_payload->'command_results') loop
 if not minion_private.exact_keys(e,array['command_id','status','error']) or e->>'status' not in ('applied','failed') or not(e->'error'='null'::jsonb or (jsonb_typeof(e->'error')='string' and length(e->>'error')<=2000)) then raise exception 'Invalid command result'; end if;
 update public.device_commands set status=e->>'status',error=e->>'error',completed_at=v_now where device_id=c.device_id and command_id=(e->>'command_id')::uuid and status='queued';
 if found then
 insert into public.audit_events values(gen_random_uuid(),c.device_id,v_lab,'device:'||c.device_id::text,'command.result',v_now,v_now,(e->>'command_id')::uuid,e->>'status',jsonb_build_object('error',e->'error'));
 end if;
 end loop;
 select coalesce(jsonb_agg(jsonb_build_object('kind',kind,'actor',actor::text,'envelope',jsonb_build_object('command_id',command_id,'issued_at',issued_at,'expires_at',expires_at,'payload',payload)) order by issued_at),'[]'::jsonb) into v_commands from public.device_commands where device_id=c.device_id and status='queued' and expires_at>v_now;
 select coalesce(jsonb_agg(jsonb_build_object('policy_id',policy_id,'version',version,'blocked_urls',blocked_urls,'allowed_urls',allowed_urls)),'[]'::jsonb) into v_policies from public.website_policies where device_id=c.device_id;
 update minion_private.device_credentials set last_sync_at=v_now where device_id=c.device_id;
 return jsonb_build_object('accepted',true,'audit_accepted',jsonb_array_length(p_payload->'audit'),'command_results_accepted',jsonb_array_length(p_payload->'command_results'),'commands',v_commands,'policies',v_policies,'server_received_at',v_now);
end; $$;

create function public.minion_revoke_device(p_device uuid) returns void language plpgsql security definer set search_path='' as $$
declare v_lab uuid;
begin
 select lab_id into v_lab from public.computers where device_id=p_device for update;
 if not public.minion_has_role(v_lab,array['admin']) then raise exception 'Forbidden' using errcode='42501'; end if;
 update minion_private.device_credentials set status='revoked' where device_id=p_device;
 update public.device_commands set status='expired',completed_at=now() where device_id=p_device and status='queued';
 insert into public.audit_events values(gen_random_uuid(),p_device,v_lab,auth.uid()::text,'device.revoked',now(),now(),null,'revoked','{}');
end; $$;
revoke all on function public.minion_revoke_device(uuid) from public,anon;
grant execute on function public.minion_revoke_device(uuid) to authenticated;

create index on public.metric_history(bucket_end);
create index on public.metric_hourly(hour_start);
create index on public.audit_events(received_at);
create index on public.device_commands(expires_at);
create index on public.alerts(resolved_at) where resolved_at is not null;
create index on minion_private.enrollment_codes(expires_at);
create index on minion_private.enrollment_codes(lab_id,created_at);

create function minion_private.maintenance_tick() returns void language plpgsql security definer set search_path='' as $$
begin
 insert into public.alerts(device_id,lab_id,kind) select device_id,lab_id,'missed_checkin' from public.computers where coalesce(last_seen_at,enrolled_at)<now()-interval '2 minutes' on conflict(device_id,kind) where resolved_at is null do nothing;
 update public.device_commands set status='expired',completed_at=now() where status='queued' and expires_at<=now();
 delete from public.metric_history where (device_id,boot_id,first_sequence,last_sequence) in (select device_id,boot_id,first_sequence,last_sequence from public.metric_history where bucket_end<now()-interval '7 days' limit 10000);
 delete from public.metric_hourly where (device_id,hour_start) in (select device_id,hour_start from public.metric_hourly where hour_start<now()-interval '30 days' limit 10000);
 delete from minion_private.enrollment_codes where code_hash in(select code_hash from minion_private.enrollment_codes where expires_at<now()-interval '1 day' limit 1000);
 delete from public.audit_events where event_id in(select event_id from public.audit_events where received_at<now()-interval '90 days' limit 10000);
 delete from public.device_commands where command_id in(select command_id from public.device_commands where expires_at<now()-interval '30 days' limit 10000);
 delete from public.alerts where alert_id in(select alert_id from public.alerts where resolved_at<now()-interval '30 days' limit 10000);
end; $$;

do $$ declare f record; begin
 for f in select p.oid::regprocedure sig from pg_proc p join pg_namespace n on n.oid=p.pronamespace where (n.nspname='public' and p.proname in ('minion_create_enrollment','minion_enroll','minion_ingest','minion_grant_material','minion_device_sync')) or n.nspname='minion_private' loop
 execute format('revoke all on function %s from public,anon,authenticated',f.sig);
 execute format('grant execute on function %s to service_role',f.sig);
 end loop;
end $$;
revoke all on function public.minion_queue_command(uuid,text,jsonb,integer) from public,anon;
revoke all on function public.minion_set_website_policy(uuid,jsonb) from public,anon;
grant execute on function public.minion_queue_command(uuid,text,jsonb,integer),public.minion_set_website_policy(uuid,jsonb) to authenticated;
revoke all on all tables in schema minion_private from public,anon,authenticated;
revoke all on schema minion_private from public,anon,authenticated;
grant usage on schema minion_private to service_role;

-- Realtime Broadcast publishes only latest metrics into membership-protected private lab topics.
do $integration$
begin
 if to_regclass('realtime.messages') is not null and to_regprocedure('realtime.send(jsonb,text,text,boolean)') is not null and to_regprocedure('realtime.topic()') is not null then
 if not (select relrowsecurity from pg_catalog.pg_class where oid='realtime.messages'::regclass) then
 raise exception 'Realtime messages RLS must already be enabled by the Supabase platform; migration cannot alter its ownership or security settings' using errcode='42501';
 end if;
 execute 'grant select on realtime.messages to authenticated';
 execute $ddl$
 create function minion_private.broadcast_latest() returns trigger language plpgsql security definer set search_path='' as $fn$
 begin
 perform realtime.send(jsonb_build_object('device_id',new.device_id,'sample',new.sample,'received_at',new.received_at),'latest','lab:'||new.lab_id::text,true);
 return new;
 end; $fn$;
 $ddl$;
 execute 'revoke all on function minion_private.broadcast_latest() from public,anon,authenticated';
 execute 'create trigger minion_latest_broadcast after insert or update on public.latest_metrics for each row execute function minion_private.broadcast_latest()';
 execute $policy$create policy minion_lab_broadcast_read on realtime.messages for select to authenticated using (
 extension='broadcast' and exists(select 1 from public.lab_memberships m where m.user_id=auth.uid() and realtime.topic()='lab:'||m.lab_id::text)
 )$policy$;
 else
 raise notice 'Supabase Realtime unavailable: private lab Broadcast not installed';
 end if;
end $integration$;

do $$ begin
 if exists(select 1 from pg_available_extensions where name='pg_cron') then
 begin
 create extension if not exists pg_cron;
 perform cron.schedule('minion-maintenance','* * * * *','select minion_private.maintenance_tick()');
 exception when insufficient_privilege or feature_not_supported then
 raise notice 'pg_cron unavailable to migration role; schedule minion_private.maintenance_tick() externally every minute';
 end;
 else raise notice 'pg_cron unavailable; schedule minion_private.maintenance_tick() externally every minute';
 end if;
end $$;
commit;
