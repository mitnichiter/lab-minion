begin;

alter table public.computers add column retired_at timestamptz;
update public.computers c set retired_at=now() from minion_private.device_credentials d where d.device_id=c.device_id and d.status='revoked';
alter table public.computers drop constraint computers_name_check;
alter table public.computers add constraint computers_name_check check (length(name) between 1 and 256);
create unique index computers_active_lab_name_ci on public.computers(lab_id,lower(name)) where retired_at is null;

create table minion_private.registration_keys (
  key_hash bytea primary key check (octet_length(key_hash)=32), lab_id uuid not null references public.labs on delete cascade,
  active boolean not null default true, created_at timestamptz not null default now()
);
create table minion_private.registration_rate (
  key_hash bytea not null references minion_private.registration_keys on delete cascade,
  bucket_start timestamptz not null, health_count integer not null default 0, registration_count integer not null default 0,
  primary key(key_hash,bucket_start)
);
revoke all on minion_private.registration_keys,minion_private.registration_rate from public,anon,authenticated,service_role;
grant select,insert,update,delete on minion_private.registration_keys,minion_private.registration_rate to service_role;
insert into public.labs(lab_id,name) values ('75b0751c-697c-4c79-a1fd-81b31b28deec','Computer Lab') on conflict(lab_id) do update set name=excluded.name;
insert into minion_private.registration_keys(key_hash,lab_id) values(decode('22e7806d3a266fb6953fb3b603e4e2adc6d72b24cbb6436cf139d4c0e36fe1ae','hex'),'75b0751c-697c-4c79-a1fd-81b31b28deec') on conflict(key_hash) do update set lab_id=excluded.lab_id,active=true;

create function public.minion_setup_health(p_key_hash text) returns jsonb language plpgsql security definer set search_path='' as $$
declare k minion_private.registration_keys; v_bucket timestamptz:=date_trunc('minute',clock_timestamp()); v_count integer; v_lab public.labs;
begin
 if p_key_hash !~ '^[0-9a-f]{64}$' then raise exception 'Unauthorized' using errcode='28000'; end if;
 select * into k from minion_private.registration_keys where key_hash=decode(p_key_hash,'hex') and active for update;
 if not found then raise exception 'Unauthorized' using errcode='28000'; end if;
 insert into minion_private.registration_rate(key_hash,bucket_start,health_count) values(k.key_hash,v_bucket,1)
 on conflict(key_hash,bucket_start) do update set health_count=minion_private.registration_rate.health_count+1 returning health_count into v_count;
 if v_count>120 then raise exception 'Rate limit' using errcode='54000'; end if;
 delete from minion_private.registration_rate where key_hash=k.key_hash and bucket_start<v_bucket-interval '2 minutes';
 select * into v_lab from public.labs where lab_id=k.lab_id;
 if not found then raise exception 'Lab unavailable' using errcode='P0002'; end if;
 return jsonb_build_object('available',true,'lab_id',v_lab.lab_id,'lab_name',v_lab.name);
end; $$;

create function public.minion_register_device(p_key_hash text,p_device uuid,p_name text,p_lan_secret text,p_token_hash text)
returns jsonb language plpgsql security definer set search_path='' as $$
declare k minion_private.registration_keys; v_bucket timestamptz:=date_trunc('minute',clock_timestamp()); v_count integer; c minion_private.device_credentials; v_lab uuid; v_name text:=btrim(p_name); v_retired boolean;
begin
 if p_key_hash is null or p_token_hash is null or p_lan_secret is null or p_key_hash !~ '^[0-9a-f]{64}$' or p_token_hash !~ '^[0-9a-f]{64}$' or p_device is null or p_device='00000000-0000-0000-0000-000000000000' or p_lan_secret !~ '^[A-Za-z0-9+/]{43}=$' or octet_length(decode(p_lan_secret,'base64'))<>32 or v_name is null or v_name='' or octet_length(v_name)>256 or v_name~'[[:cntrl:]]' then raise exception 'Invalid registration'; end if;
 select * into k from minion_private.registration_keys where key_hash=decode(p_key_hash,'hex') and active for update;
 if not found then raise exception 'Unauthorized' using errcode='28000'; end if;
 v_lab:=k.lab_id;
 select * into c from minion_private.device_credentials where device_id=p_device for update;
 if found then
   select lab_id,(retired_at is not null) into v_lab,v_retired from public.computers where device_id=p_device;
   if v_lab<>k.lab_id or v_retired or c.status<>'active' or c.lan_secret_base64<>p_lan_secret then raise exception 'Device identity cannot be claimed' using errcode='28000'; end if;
   update minion_private.device_credentials set token_hash=decode(p_token_hash,'hex') where device_id=p_device;
   update public.computers set name=v_name where device_id=p_device and retired_at is null;
 else
   insert into minion_private.registration_rate(key_hash,bucket_start,registration_count) values(k.key_hash,v_bucket,1)
   on conflict(key_hash,bucket_start) do update set registration_count=minion_private.registration_rate.registration_count+1 returning registration_count into v_count;
   if v_count>30 then raise exception 'Rate limit' using errcode='54000'; end if;
   delete from minion_private.registration_rate where key_hash=k.key_hash and bucket_start<v_bucket-interval '2 minutes';
   if (select count(*) from public.computers where lab_id=v_lab and retired_at is null)>=256 then raise exception 'Lab device capacity reached' using errcode='54000'; end if;
   insert into public.computers(device_id,lab_id,name) values(p_device,v_lab,v_name);
   insert into minion_private.device_credentials(device_id,token_hash,lan_secret_base64) values(p_device,decode(p_token_hash,'hex'),p_lan_secret);
   insert into public.audit_events(event_id,device_id,lab_id,actor,action,occurred_at,outcome,details) values(gen_random_uuid(),p_device,v_lab,'registration-key','device.enrolled',now(),'success','{}');
 end if;
 return jsonb_build_object('device_id',p_device,'lab_id',v_lab);
end; $$;

create function public.minion_retire_own_device(p_token_hash text) returns jsonb language plpgsql security definer set search_path='' as $$
declare c minion_private.device_credentials; v_lab uuid;
begin
 if p_token_hash !~ '^[0-9a-f]{64}$' then raise exception 'Unauthorized' using errcode='28000'; end if;
 select * into c from minion_private.device_credentials where token_hash=decode(p_token_hash,'hex') for update;
 if not found then raise exception 'Unauthorized' using errcode='28000'; end if;
 select lab_id into v_lab from public.computers where device_id=c.device_id for update;
 if c.status='active' then
   update minion_private.device_credentials set status='revoked' where device_id=c.device_id;
   update public.computers set retired_at=coalesce(retired_at,now()) where device_id=c.device_id;
   update public.device_commands set status='expired',completed_at=now() where device_id=c.device_id and status='queued';
   insert into public.audit_events(event_id,device_id,lab_id,actor,action,occurred_at,outcome,details) values(gen_random_uuid(),c.device_id,v_lab,'device:'||c.device_id::text,'device.retired',now(),'retired','{}');
 else
   update public.computers set retired_at=coalesce(retired_at,now()) where device_id=c.device_id;
 end if;
 return jsonb_build_object('retired',true);
end; $$;

create or replace function public.minion_revoke_device(p_device uuid) returns void language plpgsql security definer set search_path='' as $$
declare v_lab uuid;
begin
 select lab_id into v_lab from public.computers where device_id=p_device for update;
 if not public.minion_has_role(v_lab,array['admin']) then raise exception 'Forbidden' using errcode='42501'; end if;
 update minion_private.device_credentials set status='revoked' where device_id=p_device;
 update public.computers set retired_at=coalesce(retired_at,now()) where device_id=p_device;
 insert into public.audit_events values(gen_random_uuid(),p_device,v_lab,auth.uid()::text,'device.revoked',now(),now(),null,'revoked','{}');
end; $$;

revoke all on function public.minion_setup_health(text),public.minion_register_device(text,uuid,text,text,text),public.minion_retire_own_device(text) from public,anon,authenticated;
grant execute on function public.minion_setup_health(text),public.minion_register_device(text,uuid,text,text,text) to service_role;
grant execute on function public.minion_retire_own_device(text) to service_role;
-- The legacy enrollment flow is no longer served by an Edge Function.
revoke all on function public.minion_create_enrollment(uuid,uuid,text,text,integer),public.minion_enroll(text,uuid,text,text,text) from public,anon,authenticated,service_role;
commit;
