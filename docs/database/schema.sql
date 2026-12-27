-- =============================================================================
-- GitHedgehog PostgreSQL Schema & Row Level Security (RLS)
-- Strictly enforces GitHub OAuth2 (`provider = 'github'`) for all DB access.
-- Idempotent: safely upgrades from earlier schema versions.
-- Run this in the SQL editor for your PostgreSQL 15+ cloud sync database.
-- On an existing GitHub-backed deployment, apply section 3 before updating clients.
-- =============================================================================

-- Helper function: strictly verify GitHub OAuth2 provider in JWT app_metadata
create or replace function public.is_github_oauth_user()
returns boolean
language sql
stable
security invoker
set search_path = ''
as $$
  select coalesce(((select auth.jwt()) -> 'app_metadata' ->> 'provider') = 'github', false);
$$;

-- 1. User Profiles
create table if not exists public.profiles (
  id uuid primary key references auth.users(id) on delete cascade,
  github_username text not null default '',
  email text not null,
  display_name text not null,
  avatar_url text,
  auth_provider text not null default 'github',
  last_login_at bigint not null
);

-- Idempotent upgrade if table already existed with legacy provider constraint
alter table public.profiles add column if not exists github_username text not null default '';
alter table public.profiles drop constraint if exists profiles_auth_provider_check;
alter table public.profiles alter column auth_provider set default 'github';
alter table public.profiles add constraint profiles_auth_provider_check check (auth_provider = 'github') not valid;

alter table public.profiles enable row level security;
revoke all on table public.profiles from public, anon;
revoke delete on table public.profiles from authenticated;
grant select, insert, update on table public.profiles to authenticated;

drop policy if exists "profiles_google_self_select" on public.profiles;
drop policy if exists "profiles_google_self_insert" on public.profiles;
drop policy if exists "profiles_google_self_update" on public.profiles;
drop policy if exists "profiles_github_self_select" on public.profiles;
drop policy if exists "profiles_github_self_insert" on public.profiles;
drop policy if exists "profiles_github_self_update" on public.profiles;

create policy "profiles_github_self_select"
  on public.profiles for select
  to authenticated
  using (public.is_github_oauth_user() and (select auth.uid()) = id);

create policy "profiles_github_self_insert"
  on public.profiles for insert
  to authenticated
  with check (public.is_github_oauth_user() and (select auth.uid()) = id);

create policy "profiles_github_self_update"
  on public.profiles for update
  to authenticated
  using (public.is_github_oauth_user() and (select auth.uid()) = id)
  with check (public.is_github_oauth_user() and (select auth.uid()) = id);

-- 2. Multi-Repo Workspaces
create table if not exists public.workspaces (
  id uuid primary key,
  user_id uuid not null references auth.users(id) on delete cascade,
  name text not null,
  description text not null default '',
  repo_paths jsonb not null default '[]'::jsonb,
  updated_at bigint not null
);

alter table public.workspaces drop constraint if exists workspaces_repo_paths_array_check;
alter table public.workspaces add constraint workspaces_repo_paths_array_check
  check (jsonb_typeof(repo_paths) = 'array') not valid;

create index if not exists idx_workspaces_user_updated
  on public.workspaces (user_id, updated_at desc);

alter table public.workspaces enable row level security;
revoke all on table public.workspaces from public, anon;
grant select, insert, update, delete on table public.workspaces to authenticated;

drop policy if exists "workspaces_google_owner_select" on public.workspaces;
drop policy if exists "workspaces_google_owner_insert" on public.workspaces;
drop policy if exists "workspaces_google_owner_update" on public.workspaces;
drop policy if exists "workspaces_google_owner_delete" on public.workspaces;
drop policy if exists "workspaces_github_owner_select" on public.workspaces;
drop policy if exists "workspaces_github_owner_insert" on public.workspaces;
drop policy if exists "workspaces_github_owner_update" on public.workspaces;
drop policy if exists "workspaces_github_owner_delete" on public.workspaces;

create policy "workspaces_github_owner_select"
  on public.workspaces for select
  to authenticated
  using (public.is_github_oauth_user() and (select auth.uid()) = user_id);

create policy "workspaces_github_owner_insert"
  on public.workspaces for insert
  to authenticated
  with check (public.is_github_oauth_user() and (select auth.uid()) = user_id);

create policy "workspaces_github_owner_update"
  on public.workspaces for update
  to authenticated
  using (public.is_github_oauth_user() and (select auth.uid()) = user_id)
  with check (public.is_github_oauth_user() and (select auth.uid()) = user_id);

create policy "workspaces_github_owner_delete"
  on public.workspaces for delete
  to authenticated
  using (public.is_github_oauth_user() and (select auth.uid()) = user_id);

-- 3. Private Cloud Patches (standalone upgrade for existing GitHub-backed projects)
begin;

create table if not exists public.cloud_patches (
  id uuid primary key,
  share_code text not null,
  title text not null,
  description text not null default '',
  repo_name text not null,
  base_branch text not null,
  author_id uuid not null references auth.users(id) on delete cascade,
  author_email text not null,
  patch_content text not null,
  created_at bigint not null
);

-- Scope share_code uniqueness per author so private patches never collide or leak across users
alter table public.cloud_patches drop constraint if exists cloud_patches_share_code_key;
create unique index if not exists idx_cloud_patches_author_share_code
  on public.cloud_patches (author_id, share_code);

-- Composite index matches `WHERE author_id = $1 ORDER BY created_at DESC LIMIT 50`
drop index if exists public.idx_cloud_patches_created;
drop index if exists public.idx_cloud_patches_author;
create index if not exists idx_cloud_patches_author_created
  on public.cloud_patches (author_id, created_at desc);

alter table public.cloud_patches enable row level security;
revoke all on table public.cloud_patches from public, anon;
grant select, insert, update, delete on table public.cloud_patches to authenticated;

drop policy if exists "cloud_patches_google_read" on public.cloud_patches;
drop policy if exists "cloud_patches_google_insert" on public.cloud_patches;
drop policy if exists "cloud_patches_google_update" on public.cloud_patches;
drop policy if exists "cloud_patches_google_delete" on public.cloud_patches;
drop policy if exists "cloud_patches_github_read" on public.cloud_patches;
drop policy if exists "cloud_patches_github_insert" on public.cloud_patches;
drop policy if exists "cloud_patches_github_update" on public.cloud_patches;
drop policy if exists "cloud_patches_github_delete" on public.cloud_patches;

create policy "cloud_patches_github_read"
  on public.cloud_patches for select
  to authenticated
  using (public.is_github_oauth_user() and (select auth.uid()) = author_id);

create policy "cloud_patches_github_insert"
  on public.cloud_patches for insert
  to authenticated
  with check (public.is_github_oauth_user() and (select auth.uid()) = author_id);

create policy "cloud_patches_github_update"
  on public.cloud_patches for update
  to authenticated
  using (public.is_github_oauth_user() and (select auth.uid()) = author_id)
  with check (public.is_github_oauth_user() and (select auth.uid()) = author_id);

create policy "cloud_patches_github_delete"
  on public.cloud_patches for delete
  to authenticated
  using (public.is_github_oauth_user() and (select auth.uid()) = author_id);

-- New clients only use this endpoint. Unmigrated servers must reject writes
-- instead of accepting a private patch under the old shared read policy.
create or replace view public.private_cloud_patches
  with (security_invoker = true) as
  select id, share_code, title, description, repo_name, base_branch,
         author_id, author_email, patch_content, created_at
  from public.cloud_patches
  where author_id = (select auth.uid())
  with local check option;

revoke all on public.private_cloud_patches from public, anon, authenticated;
grant select, insert, delete on public.private_cloud_patches to authenticated;
notify pgrst, 'reload schema';
commit;

-- Remove old Google helper function after old policies are dropped
drop function if exists public.is_google_oauth_user();
