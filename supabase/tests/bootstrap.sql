-- TEST DATABASE ONLY. Run as a PostgreSQL superuser in a fresh empty database.
-- Production Supabase supplies auth and the API roles; no Realtime stand-ins are installed.
do $$ begin
 if to_regnamespace('auth') is not null then raise exception 'Bootstrap requires an empty test database, not an existing Supabase project'; end if;
 if not exists(select 1 from pg_roles where rolname='anon') then create role anon nologin; end if;
 if not exists(select 1 from pg_roles where rolname='authenticated') then create role authenticated nologin; end if;
 if not exists(select 1 from pg_roles where rolname='service_role') then create role service_role nologin bypassrls; end if;
 alter role service_role bypassrls;
end $$;
create schema auth;
create table auth.users(id uuid primary key,email text unique);
insert into auth.users(id,email) values('9e09c7b6-3dc5-45c4-b891-e87a59090514','android-admin-fixture@example.invalid');
create function auth.uid() returns uuid language sql stable set search_path='' as $$
 select coalesce(nullif(current_setting('request.jwt.claim.sub',true),''),nullif(current_setting('request.jwt.claims',true),'')::jsonb->>'sub')::uuid;
$$;
create function auth.jwt() returns jsonb language sql stable set search_path='' as $$
 select coalesce(nullif(current_setting('request.jwt.claims',true),'')::jsonb,'{}'::jsonb);
$$;
grant usage on schema auth to anon,authenticated,service_role;
grant execute on function auth.uid(),auth.jwt() to anon,authenticated,service_role;
